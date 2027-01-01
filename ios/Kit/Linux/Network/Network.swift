import Foundation
import Glibc

// The part of Apple's Network framework that SecureChannel and SessionLink use: one outgoing TCP
// connection over a socket. For tests on Linux only, never part of the app.

public enum NWError: Error, CustomStringConvertible {
    case posix(Int32)
    public var description: String {
        if case let .posix(e) = self { return String(cString: strerror(e)) }
        return ""
    }
}

public struct IPv4Address: CustomStringConvertible, Sendable {
    public let description: String
    public static let loopback = IPv4Address(description: "127.0.0.1")
}
public struct IPv6Address: CustomStringConvertible, Sendable { public let description: String }

public enum NWEndpoint: Sendable {
    public enum Host: Sendable, ExpressibleByStringLiteral {
        case name(String, String?), ipv4(IPv4Address), ipv6(IPv6Address)
        public init(_ s: String) {
            if s.contains(":") { self = .ipv6(IPv6Address(description: s)) }
            else if s.allSatisfy({ $0.isNumber || $0 == "." }) { self = .ipv4(IPv4Address(description: s)) }
            else { self = .name(s, nil) }
        }
        public init(stringLiteral s: String) { self.init(s) }
        var text: String {
            switch self {
            case let .name(n, _): return n
            case let .ipv4(a): return a.description
            case let .ipv6(a): return a.description
            }
        }
    }
    public struct Port: Sendable {
        public let rawValue: UInt16
        public init?(rawValue: UInt16) { self.rawValue = rawValue }
    }
    case hostPort(host: Host, port: Port)
}

public enum NWProtocolTCP {
    public final class Options {
        public var noDelay = false, enableKeepalive = false
        public var keepaliveIdle = 0, keepaliveInterval = 0, keepaliveCount = 0
        public init() {}
    }
    public struct Definition: Sendable {}
    public static let definition = Definition()
    public struct Metadata { public var availableSendBuffer: UInt32 = 0 }
}

public enum NWInterface { public enum InterfaceType { case other, wifi, cellular, wiredEthernet, loopback } }

public final class NWParameters {
    public enum ServiceClass { case bestEffort, interactiveVideo }
    public var serviceClass = ServiceClass.bestEffort
    public var prohibitedInterfaceTypes: [NWInterface.InterfaceType]?
    public init(tls: Never?, tcp: NWProtocolTCP.Options) {}
}

public struct NWPath { public var localEndpoint: NWEndpoint?, remoteEndpoint: NWEndpoint? }

public final class NWConnection: @unchecked Sendable {
    public enum State { case setup, waiting(NWError), preparing, ready, failed(NWError), cancelled }
    public enum SendCompletion { case contentProcessed((NWError?) -> Void) }
    public struct ContentContext: Sendable {
        public static let defaultMessage = ContentContext(), finalMessage = ContentContext()
    }

    public var stateUpdateHandler: ((State) -> Void)?
    public var currentPath: NWPath? { NWPath(localEndpoint: local, remoteEndpoint: .hostPort(host: host, port: port)) }
    /// nil until it is connected.
    private var local: NWEndpoint? {
        let fd = lock.withLock { self.fd }
        var a = sockaddr_in(), n = socklen_t(MemoryLayout<sockaddr_in>.size)
        guard fd >= 0, withUnsafeMutablePointer(to: &a, { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &n) } }) == 0,
              a.sin_family == sa_family_t(AF_INET), let port = NWEndpoint.Port(rawValue: UInt16(bigEndian: a.sin_port)) else { return nil }
        return .hostPort(host: .ipv4(IPv4Address(description: String(cString: inet_ntoa(a.sin_addr)))), port: port)
    }

    private let host: NWEndpoint.Host, port: NWEndpoint.Port
    private var queue: DispatchQueue!
    private var fd: Int32 = -1
    private var source: DispatchSourceRead?
    private let lock = NSLock()
    private var out: [(Data, Bool, (NWError?) -> Void)] = []
    private var flushing = false
    // On `queue`:
    private var buffer = Data()
    private var eof = false, over = false, suspended = false
    private var reads: [(min: Int, max: Int, done: (Data?, ContentContext?, Bool, NWError?) -> Void)] = []
    private let writer = DispatchQueue(label: "network.stand-in.write")

    public init(host: NWEndpoint.Host, port: NWEndpoint.Port, using: NWParameters) { self.host = host; self.port = port }

    public func metadata(definition: NWProtocolTCP.Definition) -> Any? { nil }
    public func batch(_ body: () -> Void) { body() }

    public func start(queue: DispatchQueue) {
        self.queue = queue
        let host = host.text, port = port.rawValue
        DispatchQueue.global().async {
            let r = Self.dial(host, port)
            queue.async {
                guard !self.over else { if case let .success(fd) = r { Glibc.close(fd) }; return }
                switch r {
                case let .failure(e): self.stateUpdateHandler?(.waiting(e))
                case let .success(fd):
                    self.lock.withLock { self.fd = fd }
                    let s = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
                    s.setEventHandler { [weak self] in self?.readable() }
                    s.setCancelHandler { Glibc.close(fd) }
                    self.source = s
                    s.activate()
                    self.stateUpdateHandler?(.ready)
                    self.flush()
                }
            }
        }
    }

    private static func dial(_ host: String, _ port: UInt16) -> Result<Int32, NWError> {
        var hints = addrinfo(), list: UnsafeMutablePointer<addrinfo>?
        hints.ai_socktype = Int32(SOCK_STREAM.rawValue)
        guard getaddrinfo(host, String(port), &hints, &list) == 0, let first = list else { return .failure(.posix(EHOSTUNREACH)) }
        defer { freeaddrinfo(list) }
        var error = ECONNREFUSED, next: UnsafeMutablePointer<addrinfo>? = first
        while let a = next {
            let fd = socket(a.pointee.ai_family, Int32(SOCK_STREAM.rawValue), 0)
            if Glibc.connect(fd, a.pointee.ai_addr, a.pointee.ai_addrlen) == 0 {
                var one: Int32 = 1
                setsockopt(fd, Int32(IPPROTO_TCP), TCP_NODELAY, &one, 4)
                return .success(fd)
            }
            error = errno
            Glibc.close(fd)
            next = a.pointee.ai_next
        }
        return .failure(.posix(error))
    }

    private func readable() {
        var chunk = [UInt8](repeating: 0, count: 256 << 10)
        // The last bytes and the hangup can share one notification. Read through
        // to EOF or EAGAIN: there may be no second notification for the close.
        while true {
            let n = recv(fd, &chunk, chunk.count, Int32(MSG_DONTWAIT))
            if n > 0 {
                buffer.append(contentsOf: chunk[..<n])
                continue
            }
            if n < 0, errno == EINTR { continue }
            if n < 0, errno == EAGAIN { break }
            eof = true
            source?.cancel()
            break
        }
        serve()
    }

    private func serve() {
        while !over, let r = reads.first {
            if buffer.count >= max(r.min, 1) {
                let n = min(r.max, buffer.count), d = Data(buffer.prefix(n))
                buffer = Data(buffer.dropFirst(n))
                reads.removeFirst()
                r.done(d, .defaultMessage, false, nil)
            } else if eof {
                reads.removeFirst()
                let rest = buffer
                buffer = Data()
                r.done(rest.isEmpty ? nil : rest, .finalMessage, true, nil)
            } else { return }
        }
    }

    public func receive(minimumIncompleteLength: Int, maximumLength: Int, completion: @escaping (Data?, ContentContext?, Bool, NWError?) -> Void) {
        queue.async {
            guard !self.over else { completion(nil, nil, true, .posix(ECANCELED)); return }
            self.reads.append((minimumIncompleteLength, maximumLength, completion))
            self.serve()
        }
    }

    public func send(content: Data?, contentContext: ContentContext = .defaultMessage, isComplete: Bool = false, completion: SendCompletion) {
        guard case let .contentProcessed(done) = completion else { return }
        lock.withLock { out.append((content ?? Data(), isComplete, done)) }
        flush()
    }

    private func flush() {
        writer.async {
            while true {
                let item: (Data, Bool, (NWError?) -> Void)? = self.lock.withLock { self.fd < 0 || self.out.isEmpty ? nil : self.out.removeFirst() }
                guard let (data, last, done) = item else { return }
                var ok = true
                data.withUnsafeBytes { raw in
                    var sent = 0
                    while sent < raw.count {
                        let n = Glibc.send(self.fd, raw.baseAddress! + sent, raw.count - sent, Int32(MSG_NOSIGNAL))
                        if n > 0 { sent += n } else if errno != EINTR { ok = false; return }
                    }
                }
                if last { shutdown(self.fd, Int32(SHUT_WR)) }
                self.queue.async { done(ok ? nil : .posix(EPIPE)) }
            }
        }
    }

    public func cancel() {
        queue?.async {
            guard !self.over else { return }
            self.over = true
            let waiting = self.reads
            self.reads = []
            if self.fd >= 0 { shutdown(self.fd, Int32(SHUT_RDWR)) }
            self.source?.cancel()
            for r in waiting { r.done(nil, nil, true, .posix(ECANCELED)) }
            self.stateUpdateHandler?(.cancelled)
            self.stateUpdateHandler = nil
        }
    }
}

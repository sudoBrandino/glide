import Foundation

/// A tiny line-based Unix-domain control socket: the running host serves it (0600, in its 0700
/// config folder) so `glide-host --pair` / `--paired` / `--unpair` work headless (over SSH).
/// One thread per client (at most `maxClients`); `handler` gets each line and a `reply` that
/// writes one line back.
///
/// Same-user only. The kernel-checked peer credentials (`getpeereid`) are the access control:
/// every accepted connection whose effective uid isn't ours is closed before it's read. The
/// socket's 0600 mode and the 0700 folder are a second layer, not the boundary, so a socket
/// placed in a shared folder (`$GLIDE_HOST_CONTROL_SOCKET=/tmp/…`) still only serves our user.
///
/// One server per path: `start()` holds an exclusive `flock` on `<path>.lock` for the server's
/// lifetime, taken before the stale-socket probe, so two hosts starting at once can't unlink each
/// other's live socket.
public final class ControlServer: @unchecked Sendable {
    public typealias Handler = (_ line: String, _ client: ControlClientRef) -> Void
    /// Concurrent clients served; connections past this are closed unread.
    public static let maxClients = 32
    public let path: String
    public var lockPath: String { path + ".lock" }
    private let handler: Handler
    private let sendTimeout: TimeInterval
    private let state = State()

    /// Shared with the accept thread, which doesn't retain the server (so `deinit` can stop it).
    private final class State: @unchecked Sendable {
        let lock = NSLock()
        var listenFd: Int32 = -1
        var wakeRead: Int32 = -1
        var wakeWrite: Int32 = -1
        var lockFd: Int32 = -1
        var bound = false
        var started = false
        var stopped = false
        var clients = 0
        let loopDone = DispatchSemaphore(value: 0)
    }

    /// `sendTimeout`: how long one reply write may block on a client that stopped reading before
    /// that client is dropped (`SO_SNDTIMEO`), so one stalled `wait` watcher can't wedge a
    /// broadcast.
    public init(path: String, sendTimeout: TimeInterval = 2, handler: @escaping Handler) {
        self.path = path
        self.sendTimeout = sendTimeout
        self.handler = handler
    }

    deinit { stop() }

    /// Clients being served right now.
    public var activeClients: Int { state.lock.lock(); defer { state.lock.unlock() }; return state.clients }

    /// Binds and starts accepting. Fails (without touching `path`) if another live server owns it.
    public func start() throws {
        state.lock.lock(); defer { state.lock.unlock() }
        guard !state.started else { throw ControlError.inUse(path) }
        var addr = try Self.address(path)
        Self.makeParentDirectory(of: path)
        let lk = try Self.acquireLock(lockPath, socketPath: path)
        var ok = false
        defer { if !ok { Self.releaseLock(lk, lockPath) } }
        // Holding the lock, a socket that still answers is an older host (no lockfile): leave it.
        if let c = try? ControlClient(path: path) { c.close(); throw ControlError.inUse(path) }
        unlink(path)
        let s = socket(AF_UNIX, SOCK_STREAM, 0)
        guard s >= 0 else { throw ControlError.sys("socket", errno) }
        var sOk = false
        defer { if !sOk { Darwin.close(s) } }
        Self.setCloexec(s)
        // Set on the listener so accepted sockets inherit it: Darwin refuses setsockopt (EINVAL)
        // on an accepted socket whose peer already hung up, and a write there would SIGPIPE.
        guard Self.setNoSigpipe(s) else { throw ControlError.sys("setsockopt SO_NOSIGPIPE", errno) }
        let rc = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(s, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
        guard rc == 0 else { throw ControlError.sys("bind", errno) }
        // No process-wide umask dance: tighten the node right after bind. Anyone who connects in
        // between is still refused by the getpeereid check.
        guard chmod(path, 0o600) == 0 else { let e = errno; unlink(path); throw ControlError.sys("chmod", e) }
        guard listen(s, 16) == 0 else { let e = errno; unlink(path); throw ControlError.sys("listen", e) }
        var p: [Int32] = [-1, -1]
        guard pipe(&p) == 0 else { let e = errno; unlink(path); throw ControlError.sys("pipe", e) }
        for f in p { Self.setCloexec(f) }
        _ = fcntl(p[1], F_SETFL, fcntl(p[1], F_GETFL) | O_NONBLOCK)
        state.listenFd = s
        state.wakeRead = p[0]
        state.wakeWrite = p[1]
        state.lockFd = lk
        state.bound = true
        state.started = true
        ok = true
        sOk = true
        let st = state, h = handler, timeout = sendTimeout
        Thread.detachNewThread { Self.acceptLoop(st, h, timeout) }
    }

    /// Stops accepting (idempotent): wakes and ends the accept loop, which closes the listening
    /// socket; removes the socket file (only if this server bound it) and releases the lockfile.
    /// Connected clients keep their threads until they hang up.
    public func stop() {
        state.lock.lock()
        guard state.started, !state.stopped else { state.lock.unlock(); return }
        state.stopped = true
        if state.bound { unlink(path); state.bound = false }
        var b: UInt8 = 1
        _ = write(state.wakeWrite, &b, 1)
        Self.releaseLock(state.lockFd, lockPath)
        state.lockFd = -1
        state.lock.unlock()
        // The accept thread never takes anything we hold here, so waiting can't deadlock; bounded
        // anyway in case stop() runs on a thread that something else is blocking.
        _ = state.loopDone.wait(timeout: .now() + 2)
    }

    private static func acceptLoop(_ st: State, _ handler: @escaping Handler, _ timeout: TimeInterval) {
        st.lock.lock(); let s = st.listenFd, w = st.wakeRead; st.lock.unlock()
        defer {
            st.lock.lock()
            Darwin.close(s); Darwin.close(st.wakeRead); Darwin.close(st.wakeWrite)
            st.listenFd = -1; st.wakeRead = -1; st.wakeWrite = -1
            st.lock.unlock()
            st.loopDone.signal()
        }
        while true {
            var fds = [pollfd(fd: s, events: Int16(POLLIN), revents: 0), pollfd(fd: w, events: Int16(POLLIN), revents: 0)]
            let r = poll(&fds, 2, -1)
            if r < 0 { if errno == EINTR { continue }; return }
            st.lock.lock(); let stopped = st.stopped; st.lock.unlock()
            if stopped || fds[1].revents != 0 { return }
            guard fds[0].revents & Int16(POLLIN) != 0 else {
                if fds[0].revents & Int16(POLLERR | POLLHUP | POLLNVAL) != 0 { return }
                continue
            }
            let c = accept(s, nil, nil)
            if c < 0 {
                switch errno {
                case EINTR, ECONNABORTED, EAGAIN: continue
                case EMFILE, ENFILE, ENOBUFS, ENOMEM: usleep(50_000); continue  // pressure: don't spin
                default: return
                }
            }
            setCloexec(c)
            // Only same-user peers, and only sockets a write can't SIGPIPE us through.
            guard peerIsSameUser(c), hasNoSigpipe(c) else { Darwin.close(c); continue }
            st.lock.lock()
            if st.clients >= maxClients || st.stopped { st.lock.unlock(); Darwin.close(c); continue }
            st.clients += 1
            st.lock.unlock()
            configureClientSocket(c, sendTimeout: timeout)
            let ref = ControlClientRef(fd: c)
            Thread.detachNewThread {
                let reader = LineReader(fd: c)
                while let line = reader.next() { handler(line, ref) }
                ref.release()
                st.lock.lock(); st.clients -= 1; st.lock.unlock()
            }
        }
    }

    /// True when `fd` is a Unix socket whose peer runs as our effective uid (kernel-checked).
    public static func peerIsSameUser(_ fd: Int32) -> Bool {
        var euid: uid_t = 0, egid: gid_t = 0
        guard getpeereid(fd, &euid, &egid) == 0 else { return false }
        return euid == geteuid()
    }

    static func setNoSigpipe(_ fd: Int32) -> Bool {
        var one: Int32 = 1
        return setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size)) == 0
    }

    static func hasNoSigpipe(_ fd: Int32) -> Bool {
        var v: Int32 = 0
        var len = socklen_t(MemoryLayout<Int32>.size)
        return getsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &v, &len) == 0 && v != 0
    }

    /// Write timeout for a connected socket (SO_NOSIGPIPE is set before connect / on the listener).
    static func configureClientSocket(_ c: Int32, sendTimeout: TimeInterval) {
        if sendTimeout > 0 {
            var tv = timeval(tv_sec: Int(sendTimeout), tv_usec: Int32((sendTimeout - Double(Int(sendTimeout))) * 1_000_000))
            setsockopt(c, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        }
    }

    static func setCloexec(_ fd: Int32) { _ = fcntl(fd, F_SETFD, FD_CLOEXEC) }

    /// Creates the socket's folder 0700 if it's missing (an existing folder is left as it is).
    private static func makeParentDirectory(of path: String) {
        let dir = (path as NSString).deletingLastPathComponent
        guard !dir.isEmpty else { return }
        if mkdir(dir, 0o700) != 0, errno == ENOENT {
            try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        }
    }

    /// Opens and exclusively locks `lockPath` (0600) without blocking. Retries when the file it
    /// locked was unlinked/replaced by a stopping server meanwhile, so two servers can never hold
    /// locks on different inodes of the same name.
    private static func acquireLock(_ lockPath: String, socketPath: String) throws -> Int32 {
        for _ in 0..<8 {
            let fd = open(lockPath, O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0o600)
            guard fd >= 0 else { throw ControlError.sys("open \(lockPath)", errno) }
            if flock(fd, LOCK_EX | LOCK_NB) != 0 {
                let e = errno
                Darwin.close(fd)
                if e == EWOULDBLOCK { throw ControlError.inUse(socketPath) }
                throw ControlError.sys("flock", e)
            }
            var a = stat(), b = stat()
            if fstat(fd, &a) == 0, stat(lockPath, &b) == 0, a.st_dev == b.st_dev, a.st_ino == b.st_ino {
                return fd
            }
            Darwin.close(fd)  // locked a file that's no longer at lockPath: try the new one
        }
        throw ControlError.inUse(socketPath)
    }

    /// Unlinks the lockfile while still holding it, then closes (releasing the lock).
    private static func releaseLock(_ fd: Int32, _ lockPath: String) {
        guard fd >= 0 else { return }
        unlink(lockPath)
        Darwin.close(fd)
    }

    static func address(_ path: String) throws -> sockaddr_un {
        var a = sockaddr_un()
        a.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: a.sun_path) else { throw ControlError.pathTooLong(path) }
        withUnsafeMutableBytes(of: &a.sun_path) { p in
            for (i, b) in bytes.enumerated() { p[i] = b }
            p[bytes.count] = 0
        }
        return a
    }
}

public enum ControlError: Error, CustomStringConvertible {
    case sys(String, Int32)
    case inUse(String)
    case pathTooLong(String)
    public var description: String {
        switch self {
        case let .sys(f, e): return "\(f): \(String(cString: strerror(e)))"
        case .inUse(let p): return "another Glide Host is already serving \(p)"
        case .pathTooLong(let p): return "socket path too long: \(p)"
        }
    }
}

/// Writes all of `bytes` to `fd`, retrying partial writes and EINTR. False on any other failure
/// (peer gone, or `SO_SNDTIMEO` expired on a peer that stopped reading).
func writeAll(_ fd: Int32, _ bytes: [UInt8]) -> Bool {
    var off = 0
    while off < bytes.count {
        let n = bytes[off...].withUnsafeBytes { write(fd, $0.baseAddress, $0.count) }
        if n > 0 { off += n; continue }
        if n < 0, errno == EINTR { continue }
        return false
    }
    return true
}

/// Server-side handle of one connected client (thread-safe writes; may outlive the read loop).
///
/// The fd is closed exactly once, by the client's read-loop thread (`release()`), after its last
/// `read`. Everyone else (`close()`, a failed `send`) only shuts the socket down, which ends that
/// read at once: closing it from another thread could let the reader `read` a reused fd number.
public final class ControlClientRef: @unchecked Sendable {
    private var fd: Int32  // changes only in release(), under both locks
    /// One line at a time; held across a write (bounded by the server's send timeout).
    private let writeLock = NSLock()
    /// `closed`; never held across I/O, so `isClosed` / `close()` don't wait on a stalled write.
    private let stateLock = NSLock()
    private var closed = false
    init(fd: Int32) { self.fd = fd }

    deinit { if fd >= 0 { Darwin.close(fd) } }

    /// Writes one line; returns false if the client is gone. A failed or timed-out write ends the
    /// connection (a half-written line can't be resumed); the read loop then closes the fd.
    @discardableResult
    public func send(_ line: String) -> Bool {
        writeLock.lock(); defer { writeLock.unlock() }
        stateLock.lock(); let f = closed ? -1 : fd; stateLock.unlock()
        guard f >= 0 else { return false }
        let d = Array((line.replacingOccurrences(of: "\n", with: " ") + "\n").utf8)
        if writeAll(f, d) { return true }
        close()
        return false
    }

    public var isClosed: Bool { stateLock.lock(); defer { stateLock.unlock() }; return closed }

    /// Ends the connection: no more sends, a blocked send fails at once, and the client's read
    /// loop sees EOF and finishes.
    public func close() {
        stateLock.lock(); defer { stateLock.unlock() }
        shutdownLocked()
    }

    /// The read loop is done with the fd: close it (after any send in progress).
    func release() {
        writeLock.lock(); defer { writeLock.unlock() }
        stateLock.lock(); defer { stateLock.unlock() }
        shutdownLocked()
        if fd >= 0 { Darwin.close(fd); fd = -1 }
    }

    private func shutdownLocked() {
        guard !closed else { return }
        closed = true
        Darwin.shutdown(fd, SHUT_RDWR)
    }
}

/// `wait` subscribers (`glide-host --pair`): each client at most once, closed ones pruned.
public final class ControlWatchers: @unchecked Sendable {
    private let lock = NSLock()
    private var list: [ControlClientRef] = []
    public init() {}

    /// Adds `c` unless it's already watching; false if it was.
    @discardableResult
    public func add(_ c: ControlClientRef) -> Bool {
        lock.lock(); defer { lock.unlock() }
        list.removeAll { $0.isClosed }
        if list.contains(where: { $0 === c }) { return false }
        list.append(c)
        return true
    }

    public var count: Int { lock.lock(); defer { lock.unlock() }; list.removeAll { $0.isClosed }; return list.count }

    /// Sends `line` to every watcher (outside the lock; a stalled one costs at most its send
    /// timeout and is then dropped).
    public func broadcast(_ line: String) {
        lock.lock(); list.removeAll { $0.isClosed }; let w = list; lock.unlock()
        for c in w { c.send(line) }
    }
}

final class LineReader {
    private let fd: Int32
    private var buf = [UInt8]()
    init(fd: Int32) { self.fd = fd }
    func next() -> String? {
        while true {
            if let i = buf.firstIndex(of: 0x0A) {
                let line = String(decoding: buf[..<i], as: UTF8.self)
                buf.removeSubrange(...i)
                return line.trimmingCharacters(in: CharacterSet(charactersIn: "\r"))
            }
            var chunk = [UInt8](repeating: 0, count: 4096)
            let n = chunk.withUnsafeMutableBytes { read(fd, $0.baseAddress, $0.count) }
            if n < 0, errno == EINTR { continue }
            if n <= 0 { return nil }
            buf += chunk[..<n]
            if buf.count > 65536 { return nil }  // no line that long in this protocol
        }
    }
}

/// Client side (the `glide-host --pair` CLI, tests). Reads block (a `wait` legitimately waits
/// minutes for pairing events); only writes have a timeout.
public final class ControlClient {
    private var fd: Int32
    private let reader: LineReader
    private let lock = NSLock()

    public init(path: String) throws {
        var addr = try ControlServer.address(path)
        let s = socket(AF_UNIX, SOCK_STREAM, 0)
        guard s >= 0 else { throw ControlError.sys("socket", errno) }
        ControlServer.setCloexec(s)
        // Before connect: once a host closes the connection (e.g. at its client cap) Darwin
        // refuses the option, and writing to it would SIGPIPE the CLI.
        guard ControlServer.setNoSigpipe(s) else { let e = errno; Darwin.close(s); throw ControlError.sys("setsockopt SO_NOSIGPIPE", e) }
        let rc = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(s, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
        guard rc == 0 else { let e = errno; Darwin.close(s); throw ControlError.sys("connect", e) }
        ControlServer.configureClientSocket(s, sendTimeout: 5)
        fd = s
        reader = LineReader(fd: s)
    }

    deinit { close() }

    /// Sends one line; false if the host is gone (or the connection was closed).
    @discardableResult
    public func send(_ line: String) -> Bool {
        lock.lock(); let f = fd; lock.unlock()
        guard f >= 0 else { return false }
        return writeAll(f, Array((line + "\n").utf8))
    }

    /// Next line from the server; nil when it closed the connection.
    public func readLine() -> String? {
        lock.lock(); let open = fd >= 0; lock.unlock()
        return open ? reader.next() : nil
    }

    /// Idempotent.
    public func close() {
        lock.lock(); defer { lock.unlock() }
        guard fd >= 0 else { return }
        Darwin.close(fd)
        fd = -1
    }
}

import Foundation

/// A small read-only file system for this Mac's own programs, served over NFS version 3 (RFC 1813) by this
/// process. macOS mounts it without a kernel extension or admin rights. It only ever listens on a Unix
/// socket in a private folder: on a network port every account of this Mac could ask for files, and
/// an NFS client can claim any user id. So the kernel is the only client, and the user id it gives with each request
/// is true.

/// What the files are. Numbers name files and folders, 1 is the root, and none is used twice.
protocol NfsFiles: AnyObject {
    func node(_ id: UInt64) -> NfsNode?
    func child(_ dir: UInt64, _ name: String) -> UInt64?
    /// In an order that doesn't change.
    func children(_ dir: UInt64) -> [UInt64]
    /// Calls `done` once, on any queue. Fewer bytes than asked for only at the end of the file.
    func read(_ id: UInt64, offset: UInt64, count: Int, _ done: @escaping @Sendable (Result<Data, NfsStatus>) -> Void)
}

struct NfsNode: Equatable {
    var name: String
    var isDir: Bool
    var size: UInt64 = 0
    var mtimeMs: Int64 = 0
}

enum NfsStatus: UInt32, Error {
    case ok = 0, notPermitted = 1, noEntry = 2, io = 5, access = 13, notDir = 20, isDir = 21, invalid = 22, readOnly = 30
    case stale = 70, badHandle = 10001, notSupported = 10004, tooSmall = 10005
    /// Ask again later.
    case tryLater = 10008
}

/// Numbers and strings as RFC 4506 writes them.
struct XdrWriter {
    private(set) var data = Data()
    mutating func u32(_ v: UInt32) { withUnsafeBytes(of: v.bigEndian) { data.append(contentsOf: $0) } }
    mutating func u64(_ v: UInt64) { withUnsafeBytes(of: v.bigEndian) { data.append(contentsOf: $0) } }
    mutating func flag(_ v: Bool) { u32(v ? 1 : 0) }
    mutating func fixed(_ d: Data) { data.append(d); data.append(Data(count: (4 - d.count % 4) % 4)) }
    mutating func bytes(_ d: Data) { u32(UInt32(d.count)); fixed(d) }
    mutating func add(_ w: XdrWriter) { data.append(w.data) }
}

struct XdrReader {
    private let d: Data
    private var at: Data.Index
    init(_ d: Data) { self.d = d; at = d.startIndex }

    mutating func fixed(_ n: Int) throws -> Data {
        let padded = n + (4 - n % 4) % 4
        guard n >= 0, d.endIndex - at >= padded else { throw NfsStatus.invalid }
        defer { at += padded }
        return d[at..<at + n]
    }
    mutating func u32() throws -> UInt32 { try fixed(4).reduce(0) { $0 << 8 | UInt32($1) } }
    mutating func u64() throws -> UInt64 { try fixed(8).reduce(0) { $0 << 8 | UInt64($1) } }
    mutating func bytes(max: Int) throws -> Data {
        let n = try u32()
        guard n <= max else { throw NfsStatus.invalid }
        return try fixed(Int(n))
    }
}

/// Answers one request after the other, without knowing where they come from.
final class NfsAnswers: @unchecked Sendable {
    static let nfs: UInt32 = 100_003, mount: UInt32 = 100_005
    static let readMax: UInt32 = 128 << 10
    static let root: UInt64 = 1
    /// Trial only. What root gets: 0 nothing, 1 attributes and names it already knows, 2 also lists, 3 also contents.
    static let rootLevel = Int(ProcessInfo.processInfo.environment["ROOT_LEVEL"] ?? "0") ?? 0
    nonisolated(unsafe) static var note: ((String) -> Void)?
    static func rootMay(_ proc: UInt32) -> Bool {
        switch proc { case 1, 3, 4, 18, 19, 20: rootLevel >= 1; case 16, 17: rootLevel >= 2; case 6: rootLevel >= 3; default: false }
    }

    private let files: NfsFiles
    private let uid: UInt32, gid: UInt32
    /// Handles from an earlier start are not valid.
    private let start: UInt64
    var watch: ((UInt32, UInt32, UInt32?) -> Void)?

    init(_ files: NfsFiles, uid: UInt32 = getuid(), gid: UInt32 = getgid(), start: UInt64 = .random(in: .min ... .max)) {
        self.files = files; self.uid = uid; self.gid = gid; self.start = start
    }

    /// One RPC message. `reply` runs once, maybe later. False: nothing that can be answered.
    func answer(_ call: Data, _ reply: @escaping @Sendable (Data) -> Void) -> Bool {
        var r = XdrReader(call)
        guard let xid = try? r.u32(), (try? r.u32()) == 0 else { return false }
        func accepted(_ status: UInt32, _ f: (inout XdrWriter) -> Void = { _ in }) -> Data {
            var w = XdrWriter()
            w.u32(xid); w.u32(1); w.u32(0); w.u32(0); w.u32(0); w.u32(status)
            f(&w)
            return w.data
        }
        do {
            guard try r.u32() == 2 else {
                var w = XdrWriter()
                w.u32(xid); w.u32(1); w.u32(1); w.u32(0); w.u32(2); w.u32(2)
                reply(w.data)
                return true
            }
            let prog = try r.u32(), vers = try r.u32(), proc = try r.u32()
            let flavor = try r.u32(), cred = try r.bytes(max: 400)
            _ = try r.u32(); _ = try r.bytes(max: 400)
            guard prog == Self.nfs || prog == Self.mount else { reply(accepted(1)); return true }
            guard vers == 3 else { reply(accepted(2) { $0.u32(3); $0.u32(3) }); return true }
            watch?(prog, proc, flavor == 1 ? try? Self.user(cred) : nil)
            let who = flavor == 1 ? try? Self.user(cred) : nil, mine = who == uid, rooted = who == 0 && Self.rootMay(proc)
            if who == 0 && prog == Self.nfs { Self.note?("root: procedure \(proc)") }
            if prog == Self.mount {
                guard let w = mounting(proc, mine || who == 0) else { reply(accepted(3)); return true }
                reply(accepted(0) { $0.add(w) })
            } else if proc == 6 {
                try read(&r, mine || rooted) { w in reply(accepted(0) { $0.add(w) }) }
            } else {
                guard let w = try nfs(proc, &r, mine || rooted) else { reply(accepted(3)); return true }
                reply(accepted(0) { $0.add(w) })
            }
        } catch {
            reply(accepted(4))
        }
        return true
    }

    /// The user in AUTH_SYS credentials.
    private static func user(_ d: Data) throws -> UInt32 {
        var r = XdrReader(d)
        _ = try r.u32(); _ = try r.bytes(max: 255)
        return try r.u32()
    }

    /// macOS itself asks as root for the start of a mount, whoever mounts. The answer has no name and no file in it,
    /// and what comes after it is answered to `uid` only.
    private func mounting(_ proc: UInt32, _ allowed: Bool) -> XdrWriter? {
        var w = XdrWriter()
        switch proc {
        case 0, 3, 4: break
        case 1:
            guard allowed else { w.u32(NfsStatus.access.rawValue); break }
            w.u32(0); w.bytes(handle(Self.root)); w.u32(1); w.u32(1)
        case 2, 5: w.flag(false)
        default: return nil
        }
        return w
    }

    private func handle(_ id: UInt64) -> Data {
        var w = XdrWriter()
        w.u64(start); w.u64(id)
        return w.data
    }

    private func object(_ r: inout XdrReader) throws -> Result<(UInt64, NfsNode), NfsStatus> {
        var h = XdrReader(try r.bytes(max: 64))
        guard let s = try? h.u64(), let id = try? h.u64() else { return .failure(.badHandle) }
        guard s == start, let n = files.node(id) else { return .failure(.stale) }
        return .success((id, n))
    }

    private func attributes(_ w: inout XdrWriter, _ id: UInt64, _ n: NfsNode) {
        w.u32(n.isDir ? 2 : 1); w.u32(n.isDir ? 0o500 : 0o400); w.u32(n.isDir ? 2 : 1); w.u32(uid); w.u32(gid)
        w.u64(n.size); w.u64(n.size); w.u64(0); w.u64(start); w.u64(id)
        let ms = UInt64(max(n.mtimeMs, 0))
        for _ in 0..<3 { w.u32(UInt32(truncatingIfNeeded: ms / 1000)); w.u32(UInt32(ms % 1000) * 1_000_000) }
    }

    /// "Maybe" attributes.
    private func optional(_ w: inout XdrWriter, _ o: (UInt64, NfsNode)?) {
        w.flag(o != nil)
        if let (id, n) = o { attributes(&w, id, n) }
    }

    private func nfs(_ proc: UInt32, _ r: inout XdrReader, _ mine: Bool) throws -> XdrWriter? {
        var w = XdrWriter()
        guard proc != 0 else { return w }
        // How many of the failure's parts say "nothing known".
        let blanks: [UInt32: Int] = [1: 0, 2: 2, 3: 1, 4: 1, 5: 1, 7: 2, 8: 2, 9: 2, 10: 2, 11: 2, 12: 2, 13: 2, 14: 4, 15: 3, 16: 1, 17: 1, 18: 1, 19: 1, 20: 1, 21: 2]
        guard let blank = blanks[proc] else { return nil }
        func no(_ s: NfsStatus) -> XdrWriter {
            var w = XdrWriter()
            w.u32(s.rawValue)
            for _ in 0..<blank { w.u32(0) }
            return w
        }
        if (7...15).contains(proc) || proc == 2 || proc == 21 { return no(.readOnly) }
        let id: UInt64, n: NfsNode
        switch try object(&r) {
        case let .failure(s): return no(s)
        case let .success(o): (id, n) = o
        }
        // What the kernel needs for the mount itself, it may ask as anyone. No name is in it.
        guard mine || (id == Self.root && [1, 18, 19, 20].contains(proc)) else { return no(.access) }
        w.u32(0)
        switch proc {
        case 1: attributes(&w, id, n)
        case 3:
            guard let name = String(data: try r.bytes(max: 1024), encoding: .utf8) else { return no(.noEntry) }
            guard n.isDir else { return no(.notDir) }
            // The root is the only folder that anything asks for the parent of.
            guard let c = name == "." || name == ".." ? id : files.child(id, name), let cn = files.node(c) else { return no(.noEntry) }
            w.bytes(handle(c)); optional(&w, (c, cn)); optional(&w, (id, n))
        case 4:
            // Read, look up, and (for a file) nothing to run.
            optional(&w, (id, n)); w.u32(try r.u32() & (n.isDir ? 0x3 : 0x1))
        case 5: return no(.invalid)
        case 16, 17:
            guard n.isDir else { return no(.notDir) }
            let cookie = try r.u64(); _ = try r.fixed(8)
            let small = Int(try r.u32()), most = proc == 17 ? Int(try r.u32()) : small
            guard list(&w, id, n, plus: proc == 17, from: cookie, names: small, max: min(most, Int(Self.readMax))) else { return no(.tooSmall) }
        case 18:
            optional(&w, (id, n))
            for v in [1 << 40, 0, 0, 1 << 20, 0, 0] as [UInt64] { w.u64(v) }
            w.u32(0)
        case 19:
            optional(&w, (id, n))
            for v in [Self.readMax, Self.readMax, 4096, 4096, 4096, 4096, 64 << 10] { w.u32(v) }
            w.u64(.max >> 1); w.u32(0); w.u32(1_000_000); w.u32(8)
        case 20:
            optional(&w, (id, n)); w.u32(1); w.u32(255); w.flag(true); w.flag(true); w.flag(false); w.flag(true)
        default: return nil
        }
        return w
    }

    /// False: not even one entry fits.
    private func list(_ w: inout XdrWriter, _ id: UInt64, _ n: NfsNode, plus: Bool, from: UInt64, names: Int, max: Int) -> Bool {
        optional(&w, (id, n)); w.u64(0)
        let all = files.children(id)
        var at = Int(clamping: from), used = 0, some = false
        while at < all.count {
            var e = XdrWriter()
            guard let c = files.node(all[at]) else { at += 1; continue }
            e.flag(true); e.u64(all[at]); e.bytes(Data(c.name.utf8)); e.u64(UInt64(at + 1))
            used += e.data.count
            if plus { optional(&e, (all[at], c)); e.flag(true); e.bytes(handle(all[at])) }
            if w.data.count + e.data.count + 8 > max || used > names { break }
            w.add(e)
            some = true; at += 1
        }
        guard some || at >= all.count else { return false }
        w.flag(false); w.flag(at >= all.count)
        return true
    }

    private func read(_ r: inout XdrReader, _ mine: Bool, _ done: @escaping @Sendable (XdrWriter) -> Void) throws {
        @Sendable func no(_ s: NfsStatus) { var w = XdrWriter(); w.u32(s.rawValue); w.flag(false); done(w) }
        let o = try object(&r), offset = try r.u64(), count = min(try r.u32(), Self.readMax)
        guard mine else { return no(.access) }
        switch o {
        case let .failure(s): no(s)
        case let .success((_, n)) where n.isDir: no(.isDir)
        case let .success((id, n)):
            let left = Int(clamping: n.size > offset ? n.size - offset : 0), want = min(Int(count), left)
            @Sendable func give(_ d: Data) {
                var w = XdrWriter()
                w.u32(0); optional(&w, (id, n)); w.u32(UInt32(d.count)); w.flag(offset + UInt64(d.count) >= n.size); w.bytes(d)
                done(w)
            }
            guard want > 0 else { return give(Data()) }
            files.read(id, offset: offset, count: want) {
                switch $0 {
                case let .success(d): d.count == want ? give(d) : no(.io)
                case let .failure(s): no(s)
                }
            }
        }
    }
}

/// The socket: requests and answers, each as a record with its length (RFC 5531 §11).
final class NfsSocket: @unchecked Sendable {
    private static let requestMax = 64 << 10
    let path: String
    private let answers: NfsAnswers
    private let listener: Int32
    private let lock = NSLock()
    private var open: Set<Int32> = []
    private var stopped = false

    /// `folder` is only this user's.
    init(in folder: URL, _ answers: NfsAnswers, watch: ((UInt32, UInt32, UInt32?) -> Void)? = nil) throws {
        answers.watch = watch
        path = folder.appendingPathComponent("s").path
        self.answers = answers
        var a = sockaddr_un()
        a.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: a.sun_path) else { throw FileFailure(FileStatus.io, "the path of the socket is too long") }
        withUnsafeMutableBytes(of: &a.sun_path) { $0.copyBytes(from: bytes) }
        listener = socket(AF_UNIX, SOCK_STREAM, 0)
        let len = socklen_t(MemoryLayout<sockaddr_un>.size)
        let ok = withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(listener, $0, len) } }
        guard listener >= 0, ok == 0, chmod(path, 0o600) == 0, listen(listener, 8) == 0 else {
            if listener >= 0 { close(listener) }
            throw FileFailure(FileStatus.io, "no socket for the files")
        }
        let fd = listener
        Thread.detachNewThread { [weak self] in
            while true {
                let c = accept(fd, nil, nil)
                if c < 0 { if errno == EINTR || errno == ECONNABORTED { continue }; return }
                guard let self, self.lock.withLock({ self.stopped ? false : self.open.insert(c).inserted }) else { close(c); return }
                Thread.detachNewThread { [weak self] in self?.serve(c) }
            }
        }
    }

    func stop() {
        lock.withLock {
            guard !stopped else { return }
            stopped = true
            shutdown(listener, Int32(SHUT_RDWR)); close(listener); unlink(path)
            open.forEach { shutdown($0, Int32(SHUT_RDWR)) }
        }
    }

    deinit { stop() }

    /// Answers can come from any queue, also after the connection is gone.
    private final class Line: @unchecked Sendable {
        let fd: Int32
        private let lock = NSLock()
        init(_ fd: Int32) { self.fd = fd }
        deinit { close(fd) }
        func send(_ d: Data) {
            var w = XdrWriter()
            w.u32(UInt32(d.count) | 1 << 31)
            let all = w.data + d
            lock.withLock {
                all.withUnsafeBytes { p in
                    var at = 0
                    while at < p.count {
                        let n = write(fd, p.baseAddress! + at, p.count - at)
                        if n < 0, errno == EINTR { continue }
                        guard n > 0 else { shutdown(fd, Int32(SHUT_RDWR)); return }
                        at += n
                    }
                }
            }
        }
    }

    private func serve(_ fd: Int32) {
        #if canImport(Darwin)
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
        #endif
        let line = Line(fd)
        defer { lock.withLock { _ = open.remove(fd) } }
        func take(_ n: Int) -> Data? {
            var d = Data(count: n), at = 0
            while at < n {
                let got = d.withUnsafeMutableBytes { Foundation.read(fd, $0.baseAddress! + at, n - at) }
                if got < 0, errno == EINTR { continue }
                guard got > 0 else { return nil }
                at += got
            }
            return d
        }
        var call = Data()
        while let h = take(4) {
            var r = XdrReader(h)
            let head = (try? r.u32()) ?? 0, n = Int(head & ~(1 << 31))
            guard call.count + n <= Self.requestMax, let part = n > 0 ? take(n) : Data() else { break }
            call.append(part)
            guard head >> 31 == 1 else { continue }
            guard answers.answer(call, { line.send($0) }) else { break }
            call = Data()
        }
        shutdown(fd, Int32(SHUT_RDWR))
    }
}

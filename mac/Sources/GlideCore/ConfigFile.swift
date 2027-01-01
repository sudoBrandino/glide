import Foundation

/// JSON config files (host.json, viewer.json, probe.json): read, write atomically, and read-modify-write
/// without ever replacing a file that exists but can't be decoded. Such a file still holds what
/// the user cares about (paired viewers, pinned host keys); writing defaults over it would lose
/// that for good, so a change is refused with an error the caller shows instead.
/// A config type that lists every top-level key it reads and writes: `ConfigFile.update` then
/// never treats one of them as a key from a newer release (one that is `null` in the file, say).
public protocol ConfigKeys {
    static var knownKeys: Set<String> { get }
}

extension ConfigKeys where Self: Codable {
    /// Convenience for types with a `CodingKeys: CaseIterable` enum.
    public static func keys<K: CodingKey & CaseIterable>(_: K.Type) -> Set<String> { Set(K.allCases.map(\.stringValue)) }
}

public enum ConfigFile {
    public enum Failure: Error, CustomStringConvertible, Equatable {
        /// The file exists but couldn't be read (permissions, a folder, I/O).
        case unreadable(path: String, reason: String)
        /// The file was read but isn't valid for this version (bad JSON, a value of the wrong type).
        case undecodable(path: String, reason: String)
        case unwritable(path: String, reason: String)

        public var path: String {
            switch self { case let .unreadable(p, _), let .undecodable(p, _), let .unwritable(p, _): return p }
        }

        public var description: String {
            switch self {
            case let .unreadable(p, r): return "\(p) can't be read (\(r))"
            case let .undecodable(p, r): return "\(p) is not valid (\(r))"
            case let .unwritable(p, r): return "\(p) can't be written (\(r))"
            }
        }
    }

    /// The decoded file; nil when there is no file. Throws `Failure` for any other problem.
    public static func read<T: Decodable>(_ type: T.Type, from url: URL) throws -> T? {
        guard let data = try readData(url) else { return nil }
        return try decode(T.self, data, url)
    }

    /// Writes `value` as pretty, key-sorted JSON through a uniquely named temporary file (created
    /// mode 0600, never readable by others even for a moment), flushed to disk, then renamed over
    /// the file: a reader never sees half a file, and two writers never share a temporary file.
    /// For a change to an existing file use `update`, which also keeps keys this version doesn't know.
    public static func write<T: Encodable>(_ value: T, to url: URL) throws {
        try write(value, extra: [:], to: url)
    }

    /// Read-modify-write: the current file (or `defaults()` when there is none), changed by
    /// `change`, written back and returned. Throws, writing nothing, when the existing file can't be
    /// read or decoded.
    ///
    /// Serialized across threads (one lock in this process) and across processes (`flock` on
    /// `<file>.lock`; the app and the CLI both write host.json, several viewers share viewer.json),
    /// so no change is lost to another writer's stale copy. Top-level keys this version doesn't know
    /// (written by a newer release) are written back unchanged. `change` must not call `update`.
    @discardableResult
    public static func update<T: Codable>(_ url: URL, defaults: () -> T, _ change: (inout T) throws -> Void) throws -> T {
        try withLock(url) {
            var value: T
            var unknown: [String: JSONValue] = [:]
            if let data = try readData(url) {
                value = try decode(T.self, data, url)
                unknown = try unknownKeys(in: data, decoded: value, url: url)
            } else {
                value = defaults()
            }
            try change(&value)
            try write(value, extra: unknown, to: url)
            return value
        }
    }

    /// Runs `body` holding the lock `update` uses for `url` (in this process and in others).
    public static func withLock<R>(_ url: URL, _ body: () throws -> R) throws -> R {
        try locked(url, wait: true, body)
    }

    private struct Busy: Error {}

    /// Opportunistic change to an existing file. Don't wait on either lock and
    /// don't write anything if the file is absent or the caller declines.
    static func tryUpdate<T: Codable>(_ url: URL, active: () -> Bool = { true }, _ change: (inout T) throws -> Bool) throws -> Bool {
        do {
            return try locked(url, wait: false) {
                guard active(), let data = try readData(url), active() else { return false }
                var value = try decode(T.self, data, url)
                let unknown = try unknownKeys(in: data, decoded: value, url: url)
                guard active(), try change(&value), active() else { return false }
                return try write(value, extra: unknown, to: url, active: active)
            }
        } catch is Busy { return false }
    }

    static func locked<R>(_ url: URL, wait: Bool, lockFile: (Int32, Int32) -> Int32 = { flock($0, $1) },
                          _ body: () throws -> R) throws -> R {
        if wait { processLock.lock() }
        else if !processLock.try() { throw Busy() }
        defer { processLock.unlock() }
        let lockPath = url.path + ".lock"
        let fd = open(lockPath, O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Failure.unwritable(path: url.path, reason: "can't open \(lockPath): \(String(cString: strerror(errno)))") }
        defer { _ = Darwin.close(fd) }  // closing releases the flock
        while lockFile(fd, wait ? LOCK_EX : LOCK_EX | LOCK_NB) != 0 {
            let e = errno
            if !wait && (e == EWOULDBLOCK || e == EAGAIN) { throw Busy() }
            if e == EINTR { continue }
            // A file system without flock (some network shares): the in-process lock still
            // serializes this process's writers; say once that other processes aren't.
            if e == ENOTSUP || e == EOPNOTSUPP || e == ENOLCK {
                warnNoFlockOnce(lockPath, e)
                break
            }
            throw Failure.unwritable(path: url.path, reason: "can't lock \(lockPath): \(String(cString: strerror(e)))")
        }
        return try body()
    }

    private static var warnedNoFlock = false
    /// Called with `processLock` held.
    private static func warnNoFlockOnce(_ lockPath: String, _ e: Int32) {
        guard !warnedNoFlock else { return }
        warnedNoFlock = true
        FileHandle.standardError.write(Data("config: can't lock \(lockPath) (\(String(cString: strerror(e)))); changes from other processes at the same moment may be lost\n".utf8))
    }

    /// Publishes `data` at `url` with mode 0600: written to a unique temporary file (created 0600
    /// with O_EXCL), flushed, then renamed into place. `replace` false: an existing file is left
    /// alone and this returns false (a key file another process created first wins).
    @discardableResult
    public static func writeAtomically(_ data: Data, to url: URL, replace: Bool = true, active: () -> Bool = { true }) throws -> Bool {
        guard active() else { return false }
        let dir = url.deletingLastPathComponent().path
        var template = Array("\(dir)/.\(url.lastPathComponent).XXXXXX".utf8CString)
        let fd = template.withUnsafeMutableBufferPointer { mkostemp($0.baseAddress!, O_CLOEXEC) }
        guard fd >= 0 else { throw Failure.unwritable(path: url.path, reason: String(cString: strerror(errno))) }
        let tmp = String(cString: template)
        var ok = fchmod(fd, 0o600) == 0
        if ok {
            ok = data.withUnsafeBytes { p -> Bool in
                var off = 0
                while off < p.count {
                    let n = Darwin.write(fd, p.baseAddress! + off, p.count - off)
                    if n < 0 { if errno == EINTR { continue }; return false }
                    off += n
                }
                return true
            }
        }
        // F_FULLFSYNC: the bytes are on disk before the rename makes them the file (else a power
        // loss can leave an empty host.json and every paired viewer is forgotten).
        if ok && active() { ok = fcntl(fd, F_FULLFSYNC) == 0 || fsync(fd) == 0 }
        let reason = ok ? "" : String(cString: strerror(errno))
        Darwin.close(fd)
        guard ok else { unlink(tmp); throw Failure.unwritable(path: url.path, reason: reason) }
        guard active() else { unlink(tmp); return false }
        if replace {
            guard rename(tmp, url.path) == 0 else {
                let r = String(cString: strerror(errno)); unlink(tmp)
                throw Failure.unwritable(path: url.path, reason: r)
            }
        } else {
            let linked = link(tmp, url.path) == 0, err = errno
            unlink(tmp)
            if !linked {
                if err == EEXIST { return false }
                throw Failure.unwritable(path: url.path, reason: String(cString: strerror(err)))
            }
        }
        let dfd = open(dir, O_RDONLY | O_CLOEXEC)
        if dfd >= 0 { _ = fsync(dfd); Darwin.close(dfd) }
        return true
    }

    /// Startup check of the config folder (it holds keys and pairings): it must be a folder owned by
    /// this user, followed through a symlink the user made. Access for group and others is removed
    /// (an existing folder keeps whatever mode it had when Glide didn't create it). Throws a
    /// readable reason when it belongs to someone else or isn't a folder. Nothing when missing.
    public static func secureDirectory(_ url: URL) throws {
        var st = stat()
        guard stat(url.path, &st) == 0 else {
            if errno == ENOENT { return }
            throw Failure.unreadable(path: url.path, reason: String(cString: strerror(errno)))
        }
        guard st.st_mode & S_IFMT == S_IFDIR else { throw Failure.unreadable(path: url.path, reason: "not a folder") }
        guard st.st_uid == getuid() else {
            throw Failure.unreadable(path: url.path, reason: "owned by user id \(st.st_uid), not you (\(getuid())); Glide keeps its keys and pairings there, so it won't use it")
        }
        if st.st_mode & 0o077 != 0, chmod(url.path, 0o700) != 0 {
            throw Failure.unwritable(path: url.path, reason: "can't make it private: \(String(cString: strerror(errno)))")
        }
    }

    /// Removes group and other access from a file an older build wrote (0644), without following a
    /// symlink. Files of other owners and missing files are left alone. True if it changed the mode.
    @discardableResult
    public static func tighten(_ url: URL) -> Bool {
        let fd = open(url.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        guard fd >= 0 else { return false }
        defer { Darwin.close(fd) }
        var st = stat()
        guard fstat(fd, &st) == 0, st.st_mode & S_IFMT == S_IFREG, st.st_uid == getuid(), st.st_mode & 0o077 != 0 else { return false }
        return fchmod(fd, 0o600) == 0
    }

    /// True when anything is at `url`, a dangling symlink included (lstat, not stat).
    public static func entryExists(_ url: URL) -> Bool {
        var st = stat()
        return lstat(url.path, &st) == 0
    }

    // MARK: Internals

    private static let processLock = NSLock()

    /// The file's bytes; nil when there is no file.
    private static func readData(_ url: URL) throws -> Data? {
        do { return try Data(contentsOf: url) } catch {
            let ns = error as NSError
            if ns.domain == NSCocoaErrorDomain && ns.code == NSFileReadNoSuchFileError { return nil }
            if !FileManager.default.fileExists(atPath: url.path) { return nil }
            throw Failure.unreadable(path: url.path, reason: (ns.userInfo[NSUnderlyingErrorKey] as? NSError)?.localizedDescription ?? ns.localizedDescription)
        }
    }

    private static func decode<T: Decodable>(_ type: T.Type, _ data: Data, _ url: URL) throws -> T {
        do { return try JSONDecoder().decode(T.self, from: data) } catch {
            throw Failure.undecodable(path: url.path, reason: describe(error))
        }
    }

    private static func encoder() -> JSONEncoder {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        return enc
    }

    @discardableResult
    private static func write<T: Encodable>(_ value: T, extra: [String: JSONValue], to url: URL, active: () -> Bool = { true }) throws -> Bool {
        let data: Data
        do { data = try encoder().encode(Merged(value: value, extra: extra)) } catch { throw Failure.unwritable(path: url.path, reason: "\(error)") }
        return try writeAtomically(data, to: url, active: active)
    }

    /// Top-level keys of the file that `T` doesn't know. With `ConfigKeys`, every key not in
    /// `knownKeys`; otherwise the keys absent when the decoded value is encoded again (a key `T`
    /// knows comes back whenever it held a value). Throws rather than dropping them all when the
    /// file can't be read as a JSON object.
    static func unknownKeys<T: Encodable>(in data: Data, decoded: T, url: URL) throws -> [String: JSONValue] {
        let file: [String: JSONValue]
        do { file = try JSONDecoder().decode([String: JSONValue].self, from: data) } catch {
            throw Failure.undecodable(path: url.path, reason: "not a JSON object (\(describe(error)))")
        }
        if let k = T.self as? ConfigKeys.Type {
            let known = k.knownKeys
            return file.filter { !known.contains($0.key) }
        }
        let known: [String: JSONValue]
        do { known = try JSONDecoder().decode([String: JSONValue].self, from: try encoder().encode(decoded)) } catch {
            throw Failure.unwritable(path: url.path, reason: "\(error)")
        }
        return file.filter { known[$0.key] == nil }
    }

    /// Encodes the extra keys, then `value` (whose keys win: a stale extra can never hide a change).
    private struct Merged<T: Encodable>: Encodable {
        let value: T
        let extra: [String: JSONValue]
        func encode(to encoder: Encoder) throws {
            if !extra.isEmpty {
                var c = encoder.container(keyedBy: AnyKey.self)
                for (k, v) in extra { try c.encode(v, forKey: AnyKey(k)) }
            }
            try value.encode(to: encoder)
        }
    }

    private struct AnyKey: CodingKey {
        var stringValue: String
        init(_ s: String) { stringValue = s }
        init?(stringValue: String) { self.stringValue = stringValue }
        var intValue: Int? { nil }
        init?(intValue: Int) { nil }
    }

    /// Any JSON value, kept as read (numbers stay integers when they were).
    enum JSONValue: Codable, Equatable, Sendable {
        case null, bool(Bool), int(Int64), uint(UInt64), double(Double), string(String), array([JSONValue]), object([String: JSONValue])

        init(from decoder: Decoder) throws {
            let c = try decoder.singleValueContainer()
            if c.decodeNil() { self = .null }
            else if let b = try? c.decode(Bool.self) { self = .bool(b) }
            else if let i = try? c.decode(Int64.self) { self = .int(i) }
            else if let u = try? c.decode(UInt64.self) { self = .uint(u) }
            else if let d = try? c.decode(Double.self) { self = .double(d) }
            else if let s = try? c.decode(String.self) { self = .string(s) }
            else if let a = try? c.decode([JSONValue].self) { self = .array(a) }
            else { self = .object(try c.decode([String: JSONValue].self)) }
        }

        func encode(to encoder: Encoder) throws {
            var c = encoder.singleValueContainer()
            switch self {
            case .null: try c.encodeNil()
            case let .bool(b): try c.encode(b)
            case let .int(i): try c.encode(i)
            case let .uint(u): try c.encode(u)
            case let .double(d): try c.encode(d)
            case let .string(s): try c.encode(s)
            case let .array(a): try c.encode(a)
            case let .object(o): try c.encode(o)
            }
        }
    }

    /// A short, readable reason for a decoding error: where in the file and what was wrong.
    public static func describe(_ error: Error) -> String {
        func at(_ path: [CodingKey]) -> String {
            let p = path.map { $0.intValue.map { "[\($0)]" } ?? $0.stringValue }.joined(separator: ".")
            return p.isEmpty ? "" : "\(p): "
        }
        guard let e = error as? DecodingError else { return "\(error)" }
        switch e {
        case let .typeMismatch(type, c): return "\(at(c.codingPath))expected \(type)"
        case let .valueNotFound(type, c): return "\(at(c.codingPath))missing \(type) value"
        case let .keyNotFound(key, c): return "\(at(c.codingPath + [key]))missing"
        case let .dataCorrupted(c):
            let underlying = (c.underlyingError as NSError?)?.userInfo[NSDebugDescriptionErrorKey] as? String
            return "\(at(c.codingPath))\(underlying ?? c.debugDescription)"
        @unknown default: return "\(error)"
        }
    }
}

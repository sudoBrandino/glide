import CryptoKit
import Darwin
import Foundation

// File transfer (PROTOCOL.md §6): receiver (temp file -> SHA-256 verify -> rename, never
// overwriting, quarantined), sender (directory walk refusing symlinks/special files, chunking +
// hashing) and FileTransferEngine, which runs one outgoing and one incoming transfer at a time
// for a session with FileAck flow control. Received files are never opened or executed.

/// Marks a received file or folder as downloaded from the internet (`com.apple.quarantine`), so
/// Gatekeeper checks it when it is opened, exactly like a browser download.
public enum Quarantine {
    public static let attribute = "com.apple.quarantine"

    public static func value(agent: String = "Glide", now: Date = Date()) -> String {
        // flags;hex time;agent;event id (0x0081: downloaded from the internet, not yet approved)
        String(format: "0081;%08x;%@;", UInt32(truncatingIfNeeded: Int(now.timeIntervalSince1970)), agent)
    }

    @discardableResult
    public static func mark(_ path: String, agent: String = "Glide") -> Bool {
        let v = Array(value(agent: agent).utf8)
        return setxattr(path, attribute, v, v.count, 0, XATTR_NOFOLLOW) == 0
    }

    /// Marks an open file (before it is renamed into place, so it is never visible unmarked).
    @discardableResult
    public static func mark(fd: Int32, agent: String = "Glide") -> Bool {
        let v = Array(value(agent: agent).utf8)
        return fsetxattr(fd, attribute, v, v.count, 0, 0) == 0
    }

    public static func read(_ path: String) -> String? {
        var buf = [UInt8](repeating: 0, count: 256)
        let n = getxattr(path, attribute, &buf, buf.count, 0, XATTR_NOFOLLOW)
        return n > 0 ? String(decoding: buf[..<n], as: UTF8.self) : nil
    }
}

func errnoText(_ what: String, _ e: Int32 = errno) -> FileFailure {
    FileFailure(e == ENOSPC || e == EDQUOT ? FileStatus.noSpace : FileStatus.io, "\(what): \(String(cString: strerror(e)))")
}

/// One incoming transfer, written under `root`. Each file goes to a temp file in the receiver's
/// own hidden staging folder (`root/.glide-staging`), is verified (size + SHA-256), quarantined,
/// then renamed into its final folder with RENAME_EXCL
/// (never replacing anything; "a (2).txt" if taken). Each top-level folder of the offer becomes a
/// new folder ("Photos (2)" if "Photos" exists): nothing is merged into an existing folder.
public final class FileIncoming {
    public let id: UInt32
    public let root: URL
    let entries: [FileEntry]
    let rel: [[String]]
    var tops: [String: String] = [:]
    /// Top-level folder → index of its last file (a folder whose files all arrived is complete).
    let topLast: [String: Int]
    var fd: Int32 = -1
    /// The open temp file's folder (O_DIRECTORY | O_NOFOLLOW) and name in it. `tmp` is set only
    /// once the file was created by us, so cleanup never removes anyone else's file.
    var dirFD: Int32 = -1
    /// The staging folder (`stagingName` in `root`, O_NOFOLLOW) holding the temp file.
    var stagingFD: Int32 = -1
    var tmp = ""
    var dir = ""
    var written: UInt64 = 0
    var hash = SHA256()
    var next = 0
    public private(set) var received: UInt64 = 0
    public let total: UInt64
    /// Top-level items created (files and folders), in order.
    public private(set) var saved: [URL] = []
    /// Completed files that `takeTransferred` already told about (an earlier connection's).
    var told = 0
    /// Quarantines a created folder, or a received file (its temp path, before the rename).
    /// nil: `Quarantine.mark`, and files are marked through their descriptor instead.
    var mark: ((String) -> Void)?
    /// Completed files (paths), for the fallback flush when the volume can't be synced at once.
    var completed: [String] = []
    /// Flushes the volume holding `root` (test hook).
    public var syncVolume: (Int32) -> Int32 = { fsync_volume_np($0, SYNC_VOLUME_WAIT) }
    /// The random part of temp names (test hook).
    public var tempToken: () -> UInt64 = { UInt64.random(in: .min ... .max) }

    public init(id: UInt32, root: URL, entries: [FileEntry], rel: [[String]], mark: ((String) -> Void)? = nil) throws {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        self.id = id; self.root = root; self.entries = entries; self.rel = rel; self.mark = mark
        var last: [String: Int] = [:]
        for (i, r) in rel.enumerated() where r.count > 1 { last[r[0]] = i }
        topLast = last
        total = entries.reduce(0) { $0 + $1.size }
        Self.sweepStaleTemps(in: root)
    }

    /// Temp files are `.glide-<id>-<index>-<random>.part` in `root/<stagingName>`: a folder only
    /// the receiver writes to, so cleaning it up can never touch a received or a user's file,
    /// whatever it is named. Removed again once empty.
    static let tempPrefix = ".glide-", tempSuffix = ".part"
    public static let stagingName = ".glide-staging"
    /// A temp file untouched this long belongs to a transfer that died (crash, power loss): live
    /// transfers write continuously and time out after 60–120 s without progress.
    static let staleTempAge: TimeInterval = 3600

    /// Our temp file names: exactly `.glide-<8 hex>-<index>-<16 hex>.part`, or the older
    /// `.glide-<8 hex>-<index>.part`.
    static func isTempName(_ name: String) -> Bool {
        guard name.hasPrefix(tempPrefix), name.hasSuffix(tempSuffix) else { return false }
        let parts = name.dropFirst(tempPrefix.count).dropLast(tempSuffix.count).split(separator: "-", omittingEmptySubsequences: false)
        func hex(_ s: Substring, _ n: Int) -> Bool { s.count == n && s.allSatisfy(\.isHexDigit) }
        func index(_ s: Substring) -> Bool { !s.isEmpty && s.count <= 10 && s.allSatisfy { $0 >= "0" && $0 <= "9" } }
        switch parts.count {
        case 2: return hex(parts[0], 8) && index(parts[1])
        case 3: return hex(parts[0], 8) && index(parts[1]) && hex(parts[2], 16)
        default: return false
        }
    }

    /// Removes stale temp files from `root`'s staging folder only (never anything in `root`
    /// itself or elsewhere): regular files with our name pattern that nobody wrote to for an
    /// hour. Then removes the staging folder if that left it empty.
    static func sweepStaleTemps(in root: URL, now: Date = Date()) {
        let rfd = Darwin.open(root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        guard rfd >= 0 else { return }
        defer { Darwin.close(rfd) }
        let sfd = openat(rfd, stagingName, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard sfd >= 0 else { return }  // none (or not a real folder: then not ours)
        defer { Darwin.close(sfd) }
        // Names via the descriptor's directory stream: never another folder swapped in by path.
        var names: [String] = []
        let dup = Darwin.dup(sfd)
        if dup >= 0, let dir = fdopendir(dup) {
            while let ent = readdir(dir) {
                let name = withUnsafeBytes(of: ent.pointee.d_name) { String(decoding: $0.prefix(Int(ent.pointee.d_namlen)), as: UTF8.self) }
                names.append(name)
            }
            closedir(dir)
        } else if dup >= 0 {
            Darwin.close(dup)
        }
        for name in names where isTempName(name) {
            var st = stat()
            guard fstatat(sfd, name, &st, AT_SYMLINK_NOFOLLOW) == 0, (st.st_mode & S_IFMT) == S_IFREG else { continue }
            let mtime = TimeInterval(st.st_mtimespec.tv_sec) + TimeInterval(st.st_mtimespec.tv_nsec) / 1e9
            if now.timeIntervalSince1970 - mtime >= staleTempAge { _ = unlinkat(sfd, name, 0) }
        }
        _ = unlinkat(rfd, stagingName, AT_REMOVEDIR)  // only succeeds when empty
    }

    /// Opens (creating it if needed) `root`'s staging folder. A symlink or anything but a real
    /// folder there is refused.
    func openStaging() throws {
        if stagingFD >= 0 { return }
        let rfd = Darwin.open(root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        if rfd < 0 { throw errnoText("cannot open folder") }
        defer { Darwin.close(rfd) }
        // Twice: another transfer's cleanup may remove the (empty) folder between the two calls.
        for _ in 0 ..< 2 {
            if mkdirat(rfd, Self.stagingName, 0o700) != 0, errno != EEXIST { throw errnoText("cannot create the staging folder") }
            let s = openat(rfd, Self.stagingName, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            if s >= 0 { stagingFD = s; return }
            if errno != ENOENT { throw errnoText("cannot open the staging folder") }
        }
        throw errnoText("cannot open the staging folder")
    }

    /// Closes the staging folder and removes it if it is empty.
    func closeStaging() {
        guard stagingFD >= 0 else { return }
        Darwin.close(stagingFD); stagingFD = -1
        let rfd = Darwin.open(root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        if rfd >= 0 { _ = unlinkat(rfd, Self.stagingName, AT_REMOVEDIR); Darwin.close(rfd) }
    }

    deinit { abort() }

    public var fileCount: Int { entries.count }
    public var allDone: Bool { next == entries.count }
    /// Where it is: the file that is next to complete, and how much of it is here (§6.9).
    var position: (index: UInt32, offset: UInt64) { (UInt32(next), fd >= 0 ? written : 0) }
    /// What the other side calls this transfer by (§6.9).
    var fingerprint: Data { FileMessage.offer(id: id, totalBytes: total, files: entries).fingerprint }

    func dirFor(_ index: Int) throws -> String {
        let comps = rel[index]
        if comps.count == 1 { return root.path }
        let top = comps[0]
        if tops[top] == nil {
            var n = 1
            while true {
                let cand = FileNames.withSuffix(top, n, isDir: true)
                let p = root.appendingPathComponent(cand).path
                var st = stat()
                if lstat(p, &st) != 0 {
                    if mkdir(p, 0o755) == 0 {
                        markPath(p)
                        saved.append(URL(fileURLWithPath: p, isDirectory: true))
                        tops[top] = cand
                        break
                    }
                    if errno != EEXIST { throw errnoText("cannot create folder") }
                }
                n += 1
                if n > 9999 { throw FileFailure(FileStatus.io, "no free folder name") }
            }
        }
        var d = root.appendingPathComponent(tops[top]!).path
        for c in comps[1..<(comps.count - 1)] {
            d += "/" + c
            if mkdir(d, 0o755) == 0 { markPath(d) } else {
                var st = stat()
                guard errno == EEXIST, lstat(d, &st) == 0, (st.st_mode & S_IFMT) == S_IFDIR else { throw errnoText("cannot create folder") }
            }
        }
        return d
    }

    func markPath(_ p: String) {
        if let mark { mark(p) } else { Quarantine.mark(p) }
    }

    func open(_ index: Int) throws {
        closeFiles()
        dir = try dirFor(index)
        // The download folder itself may be a symlink (the user's choice); folders this transfer
        // created are opened without following one.
        dirFD = Darwin.open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC | (dir == root.path ? 0 : O_NOFOLLOW))
        if dirFD < 0 { throw errnoText("cannot open folder") }
        try openStaging()
        // Random bits: a leftover never collides with ours for long.
        for _ in 0 ..< 8 {
            let name = String(format: "%@%08x-%d-%016llx%@", Self.tempPrefix, id, index, tempToken(), Self.tempSuffix)
            let f = openat(stagingFD, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o644)
            if f >= 0 { fd = f; tmp = name; break }
            if errno != EEXIST { throw errnoText("cannot create file") }
        }
        if fd < 0 { throw FileFailure(FileStatus.io, "cannot create file: no free temporary name") }
        written = 0
        hash = SHA256()
    }

    /// Closes the temp file and folders, removing the temp file if it is still ours, and the
    /// staging folder if that left it empty.
    func closeFiles() {
        if fd >= 0 { Darwin.close(fd); fd = -1 }
        if !tmp.isEmpty, stagingFD >= 0 { _ = unlinkat(stagingFD, tmp, 0) }
        tmp = ""
        if dirFD >= 0 { Darwin.close(dirFD); dirFD = -1 }
        closeStaging()
    }

    func checkIndex(_ index: UInt32) throws {
        if Int(index) != next || Int(index) >= entries.count {
            throw FileFailure(FileStatus.protocolError, "data for file \(index), expected \(next)")
        }
    }

    public func chunk(index: UInt32, offset: UInt64, data: Data) throws {
        try checkIndex(index)
        if fd < 0 { try open(Int(index)) }
        let size = entries[Int(index)].size
        if offset != written || data.isEmpty || data.count > FileMessage.chunkMax || written + UInt64(data.count) > size {
            throw FileFailure(FileStatus.protocolError, "bad chunk (file \(index), offset \(offset), \(data.count) bytes)")
        }
        try data.withUnsafeBytes { (p: UnsafeRawBufferPointer) in
            var off = 0
            while off < p.count {
                let n = Darwin.write(fd, p.baseAddress! + off, p.count - off)
                if n < 0 { if errno == EINTR { continue }; throw errnoText("write failed") }
                off += n
            }
        }
        hash.update(data: data)
        written += UInt64(data.count)
        received += UInt64(data.count)
    }

    /// File `index` is complete: verify, quarantine, rename into place. Returns the saved path.
    @discardableResult
    public func end(index: UInt32, sha256: Data) throws -> URL {
        try checkIndex(index)
        if fd < 0 { try open(Int(index)) }  // empty file
        let e = entries[Int(index)]
        let digest = Data(hash.finalize())
        defer { closeFiles() }
        guard written == e.size, digest == sha256 else {
            throw FileFailure(FileStatus.verify, "'\(e.path)' does not match its SHA-256 / size")
        }
        if let t = FileTimes.split(e.mtimeMs) {
            var tv = [timeval(tv_sec: t.sec, tv_usec: t.usec), timeval(tv_sec: t.sec, tv_usec: t.usec)]
            _ = futimes(fd, &tv)
        }
        if let mark { mark(root.path + "/" + Self.stagingName + "/" + tmp) } else { Quarantine.mark(fd: fd) }
        // The descriptor stays open until the result is checked: our inode can't be reused.
        var before = stat()
        if fstat(fd, &before) != 0 { throw errnoText("cannot save file") }
        let name = rel[Int(index)].last!
        var n = 1
        while true {
            let candName = FileNames.withSuffix(name, n, isDir: false)
            if renameatx_np(stagingFD, tmp, dirFD, candName, UInt32(RENAME_EXCL)) == 0 {
                tmp = ""
                // What now sits at the final name must be the file we wrote and verified.
                var after = stat()
                guard fstatat(dirFD, candName, &after, AT_SYMLINK_NOFOLLOW) == 0,
                      after.st_dev == before.st_dev, after.st_ino == before.st_ino else {
                    _ = unlinkat(dirFD, candName, 0)
                    throw FileFailure(FileStatus.io, "'\(e.path)' was replaced while being saved")
                }
                Darwin.close(fd); fd = -1
                let url = URL(fileURLWithPath: dir + "/" + candName)
                completed.append(url.path)
                if rel[Int(index)].count == 1 { saved.append(url) }
                next += 1
                return url
            }
            if errno != EEXIST || n >= 9999 { throw errnoText("cannot save file") }
            n += 1
        }
    }

    /// Makes every received file durable, once per transfer (not per file): flushes the volume
    /// holding `root` (data and metadata, all subfolders), or, where that isn't supported (some
    /// network volumes), each completed file and the download folder. Call before Done.
    public func syncToDisk() throws {
        let rfd = Darwin.open(root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        if rfd < 0 { throw errnoText("flush failed") }
        defer { Darwin.close(rfd) }
        if syncVolume(rfd) == 0 { return }
        for p in completed {
            let f = Darwin.open(p, O_RDONLY | O_NOFOLLOW | O_CLOEXEC)
            if f < 0 { throw errnoText("flush failed") }
            let r = fsync(f)
            let e = errno
            Darwin.close(f)
            if r != 0 { throw errnoText("flush failed", e) }
        }
        _ = fsync(rfd)
    }

    /// What has arrived since it was asked last, and stays on disk: the completed files.
    func takeTransferred() -> FileTransferred? {
        let from = told
        guard next > from else { return nil }
        told = next
        let names = allDone && from == 0 ? saved.map(\.lastPathComponent) : FileTransferred.names(rel[from..<next].lazy.map { $0[0] })
        return FileTransferred(files: next - from, bytes: entries[from..<next].reduce(0) { $0 + $1.size }, names: names)
    }

    /// Stop: remove the partial file (completed files stay). Folders this transfer created whose
    /// files didn't all arrive are renamed "<name> (incomplete)", so a cut-off folder doesn't pass
    /// for a complete one under its real name; finished folders keep theirs. Never replaces anything.
    public func abort() {
        closeFiles()
        guard !allDone else { return }
        for (top, made) in tops where (topLast[top] ?? Int.max) >= Int(next) {
            let from = root.appendingPathComponent(made).path
            var err: Int32 = 0
            for n in 1...9999 {
                let to = root.appendingPathComponent(FileNames.withSuffix("\(made) (incomplete)", n, isDir: true))
                if renamex_np(from, to.path, UInt32(RENAME_EXCL)) == 0 {
                    if let i = saved.firstIndex(where: { $0.path == from }) { saved[i] = URL(fileURLWithPath: to.path, isDirectory: true) }
                    err = 0
                    break
                }
                err = errno
                if err != EEXIST { break }
            }
            if err != 0 { NSLog("glide: cannot mark %@ as incomplete: %s", from, strerror(err)) }
        }
        tops = [:]
    }
}

public struct FileSource {
    public var url: URL
    public var entry: FileEntry
}

public struct FileCollection {
    public var files: [FileSource] = []
    /// What was left out and why (symlinks, special files, too deep).
    public var skipped: [String] = []
    public var total: UInt64 = 0
}

public enum FileCollector {
    static func mtimeMs(_ st: stat) -> Int64 { Int64(st.st_mtimespec.tv_sec) * 1000 + Int64(st.st_mtimespec.tv_nsec) / 1_000_000 }

    /// Picked/copied items -> the files to send, folders recursively with relative paths
    /// (names in NFC). Symlinks and special files are refused, never followed.
    public static func collect(_ urls: [URL], limits: FileLimits) -> Result<FileCollection, FileFailure> {
        var out = FileCollection()
        func add(_ url: URL, _ rel: String, _ st: stat) -> FileFailure? {
            out.total += UInt64(st.st_size)
            out.files.append(FileSource(url: url, entry: FileEntry(path: rel, size: UInt64(st.st_size), mtimeMs: mtimeMs(st))))
            if out.files.count > limits.maxFiles { return FileFailure(FileStatus.tooLarge, "more than \(limits.maxFiles) files") }
            if out.total > limits.maxTotalBytes { return FileFailure(FileStatus.tooLarge, "more than \(FileOffers.byteText(limits.maxTotalBytes))") }
            return nil
        }
        func walk(_ dir: URL, _ rel: String, _ depth: Int) -> FileFailure? {
            guard let names = try? FileManager.default.contentsOfDirectory(atPath: dir.path) else {
                out.skipped.append("\(rel) (can't read)"); return nil
            }
            for name in names.sorted() {
                if name == ".DS_Store" { continue }
                let u = dir.appendingPathComponent(name)
                let r = rel + "/" + name.precomposedStringWithCanonicalMapping
                var st = stat()
                guard lstat(u.path, &st) == 0 else { continue }
                switch st.st_mode & S_IFMT {
                case S_IFLNK: out.skipped.append("\(r) (link)")
                case S_IFDIR:
                    if depth + 1 >= FileNames.maxDepth { out.skipped.append("\(r) (too deeply nested)") } else if let f = walk(u, r, depth + 1) { return f }
                case S_IFREG: if let f = add(u, r, st) { return f }
                default: out.skipped.append("\(r) (not a regular file)")
                }
            }
            return nil
        }
        for url in urls {
            let name = url.lastPathComponent.precomposedStringWithCanonicalMapping
            var st = stat()
            guard !name.isEmpty, name != "/", lstat(url.path, &st) == 0 else { out.skipped.append("\(name.isEmpty || name == "/" ? "an item" : name) (missing)"); continue }
            switch st.st_mode & S_IFMT {
            case S_IFLNK: out.skipped.append("\(name) (link)")
            case S_IFDIR: if let f = walk(url, name, 1) { return .failure(f) }
            case S_IFREG: if let f = add(url, name, st) { return .failure(f) }
            default: out.skipped.append("\(name) (not a regular file)")
            }
        }
        return .success(out)
    }
}

/// What went over in one transfer, however it ended (for the audit log).
public struct FileTransferred: Equatable, Sendable {
    public var files: Int
    public var bytes: UInt64
    /// The top-level files and folders these belong to.
    public var names: [String]
    /// One file that was cut short; `bytes` is the part that was sent.
    public var partial: Bool
    public init(files: Int, bytes: UInt64, names: [String], partial: Bool = false) {
        self.files = files; self.bytes = bytes; self.names = names; self.partial = partial
    }

    /// `tops` without repeats, in order.
    static func names<S: Sequence>(_ tops: S) -> [String] where S.Element == String {
        var seen = Set<String>()
        return tops.filter { seen.insert($0).inserted }
    }
}

/// One outgoing transfer: yields chunk/end messages in order, hashing as it reads. `strict` (§6.7,
/// where the list may be older than the reading): the modification time must match the list too,
/// before and after, and a changed or missing file is reported by its path alone.
public final class FileOutgoing {
    public let id: UInt32
    let files: [FileSource]
    /// Starts with this file (of this connection, §6.9).
    var first: Int
    var idx = 0
    var fd: Int32 = -1
    var pos: UInt64 = 0
    var hash = SHA256()
    public private(set) var sent: UInt64 = 0
    public let total: UInt64

    let strict: Bool
    /// It went on after a lost connection: the modification time must match the list here too.
    var resumed = false
    /// The other side has this much of file `idx` already: it is read, but not sent again.
    var skip: UInt64 = 0
    /// Where the files are, if nobody else needs them.
    var held: DropFolder?

    /// Starts with file `first` of `c`.
    public init(id: UInt32, _ c: FileCollection, first: Int = 0, strict: Bool = false) {
        self.id = id; files = c.files; total = c.total; self.strict = strict; self.first = first; idx = first
    }
    deinit { if fd >= 0 { close(fd) } }

    public var fileCount: Int { files.count }
    /// Files before this one were sent (or skipped by `first`).
    public var filesSent: Int { idx }
    /// `next` would open another file now.
    public var startsFile: Bool { fd < 0 && idx < files.count }
    public var offer: FileMessage { .offer(id: id, totalBytes: total, files: files.map(\.entry)) }

    /// Goes on at byte `offset` of file `index`, on a new connection (§6.9). False = that can't be:
    /// nothing changes then.
    func goOn(index: UInt32, offset: UInt64) -> Bool {
        let i = Int(index)
        guard i < files.count ? offset <= files[i].entry.size : i == files.count && offset == 0 else { return false }
        // Empty files don't move the bytes, so the files count too. The next one's start is as far as the
        // end of this one.
        let at = files[..<i].reduce(0) { $0 + $1.entry.size } + offset
        guard at <= sent, i <= idx else { return false }
        pause()
        first = i; idx = i; pos = 0; skip = offset; sent = at; resumed = true
        return true
    }

    /// No file is held open while it waits for a connection.
    func pause() {
        if fd >= 0 { close(fd); fd = -1 }
    }

    /// What has been sent so far: the files whose contents are out completely, and the one that was
    /// cut short. It goes by what left this Mac and never by what the peer says: a modified one
    /// could take the files and not confirm them.
    public var transferred: [FileTransferred] {
        func made(_ f: ArraySlice<FileSource>, _ bytes: UInt64, partial: Bool) -> FileTransferred {
            FileTransferred(files: f.count, bytes: bytes, names: FileTransferred.names(f.lazy.map { String($0.entry.path.prefix { $0 != "/" }) }), partial: partial)
        }
        let at = fd >= 0 && skip == 0 ? pos : 0
        // All of its bytes are out; only its FileEnd is missing.
        let whole = at > 0 && at == files[idx].entry.size ? idx + 1 : idx
        var out: [FileTransferred] = []
        if whole > first { out.append(made(files[first..<whole], files[first..<whole].reduce(0) { $0 + $1.entry.size }, partial: false)) }
        if at > 0, whole == idx { out.append(made(files[idx...idx], at, partial: true)) }
        return out
    }

    private func changed(_ what: String) -> FileFailure {
        let path = files[idx].entry.path
        return FileFailure(FileStatus.sourceChanged, strict ? path : "'\(path)' \(what)")
    }

    private func sameTime(_ st: stat) -> Bool { !(strict || resumed) || FileCollector.mtimeMs(st) == files[idx].entry.mtimeMs }

    /// Opens the next file and checks that it is still the one in the list.
    private func openFile() throws {
        let f = files[idx]
        pos = 0  // before anything can throw: `transferred` goes by it
        hash = SHA256()
        // O_NONBLOCK: a pipe put in the file's place would hold open() up; fstat refuses it below.
        fd = open(f.url.path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
        if fd < 0 {
            if strict, errno == ENOENT || errno == ELOOP || errno == ENOTDIR { throw changed("is gone") }
            throw errnoText("cannot read '\(f.entry.path)'")
        }
        var st = stat()
        guard fstat(fd, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG, UInt64(st.st_size) == f.entry.size, sameTime(st) else { throw changed("changed") }
    }

    /// The next `want` bytes of the open file, or less if it ends there. They count for its hash.
    private func readFile(_ want: Int) throws -> Data {
        var buf = Data(count: want)
        var got = 0
        try buf.withUnsafeMutableBytes { (p: UnsafeMutableRawBufferPointer) in
            while got < want {
                let n = read(fd, p.baseAddress! + got, want - got)
                if n < 0 { if errno == EINTR { continue }; throw errnoText("cannot read '\(files[idx].entry.path)'") }
                if n == 0 { break }
                got += n
            }
        }
        if got == 0 { throw changed("got shorter while being sent") }
        if got < want { buf = buf.prefix(got) }
        hash.update(data: buf)
        pos += UInt64(got)
        return buf
    }

    /// Reads a piece of what the other side has already, for the hash. True = call again.
    func catchUp() throws -> Bool {
        guard skip > 0 else { return false }
        if fd < 0 { try openFile() }
        _ = try readFile(Int(min(skip - pos, 1 << 20)))
        if pos == skip { skip = 0 }
        return skip > 0
    }

    /// The next chunk or end message; nil once every file has been sent.
    public func next() throws -> FileMessage? {
        guard idx < files.count else { return nil }
        while try catchUp() {}
        if fd < 0 { try openFile() }
        let size = files[idx].entry.size
        if pos < size {
            let off = pos
            let data = try readFile(Int(min(size - pos, UInt64(FileMessage.chunkMax))))
            sent += UInt64(data.count)
            return .chunk(id: id, index: UInt32(idx), offset: off, data: data)
        }
        var one: UInt8 = 0
        if read(fd, &one, 1) > 0 { throw changed("grew while being sent") }
        var after = stat()
        guard fstat(fd, &after) == 0, sameTime(after) else { throw changed("changed while being sent") }
        close(fd); fd = -1
        let index = UInt32(idx)
        idx += 1
        return .end(id: id, index: index, sha256: Data(hash.finalize()))
    }
}

/// Runs file transfers for one session (host side, or a test peer). All state lives on `queue`.
public final class FileTransferEngine: @unchecked Sendable {
    public struct Config {
        public var downloadDir: URL
        public var limits: FileLimits
        public var receive: Bool
        /// Files may go to the other side. (Whoever calls `sendItems` asks for itself.)
        public var send = true
        /// Files that were copied here may go to the other side.
        public var sendCopied = true
        /// Our transfer ids get bit 31 (the host).
        public var hostRole: Bool
        /// Quarantine hook (tests); nil: `Quarantine` (files through their descriptor).
        public var mark: ((String) -> Void)?
        /// The other side's name in messages for the person here.
        public var peer: String
        /// What earlier connections left there goes on, and what this one leaves is kept, once
        /// `identify` named the other side (§6.9).
        public var kept: KeptTransfers
        public init(downloadDir: URL, limits: FileLimits = FileLimits(), receive: Bool = true, hostRole: Bool = true, peer: String = "the viewer",
                    mark: ((String) -> Void)? = nil, kept: KeptTransfers = KeptTransfers()) {
            self.downloadDir = downloadDir; self.limits = limits; self.receive = receive; self.hostRole = hostRole; self.peer = peer; self.mark = mark
            self.kept = kept
        }
    }

    public enum Event {
        case started(incoming: Bool, files: Int, bytes: UInt64)
        case received(files: Int, bytes: UInt64, dir: URL, items: [URL])
        /// The other side verified and saved them.
        case sent(files: Int, bytes: UInt64)
        /// For the audit log, not the user: what was sent or received, however the transfer ended
        /// and whatever the peer said about it.
        case transferred(incoming: Bool, FileTransferred)
        case failed(String)
        case info(String)
        /// The connection is gone; the transfers go on once it is back (§6.9).
        case paused
        /// A transfer goes on after a lost connection.
        case goesOn(incoming: Bool, files: Int, bytes: UInt64)
    }

    public struct Progress: Equatable {
        public var incoming: Bool
        public var files: Int
        public var done: UInt64
        public var total: UInt64
    }

    enum Phase: Equatable {
        case offered
        /// Viewer: asked the host where to go on (§6.9).
        case asked
        case sending, waitDone
    }

    public let queue = DispatchQueue(label: "glide.files", qos: .utility)
    public var config: Config
    /// Sends a message to the peer; `bulk` = a file chunk (low priority).
    public var send: (FileMessage, _ bulk: Bool) -> Void = { _, _ in }
    /// May a chunk be sent right now? (e.g. the connection has no video backlog). Polled.
    public var canSendBulk: () -> Bool = { true }
    public var onEvent: (Event) -> Void = { _ in }

    /// Re-check the bulk gate now (e.g. a chunk left the connection's send queue). Any thread.
    public func kick() { queue.async { [self] in pump() } }
    /// Limits the peer accepts (nil: unknown).
    public var peerLimits: FileLimits?

    /// Asked before a transfer is offered and before each of its files: why it may not go on.
    public typealias Withheld = () -> String?
    var pending: [(items: FileItems, withheld: Withheld?)] = []
    var out: FileOutgoing? { didSet { if out == nil { outItems = FileItems() } } }
    var outWithheld: Withheld?
    /// Why what was copied here may not go on now (a locked Mac): asked for a kept transfer of such files
    /// and before each of its files. Without it they never go on.
    public var withheldCopied: Withheld?
    /// What `out` was made of, to offer it again.
    var outItems = FileItems()
    /// `out` was kept until then.
    var outUntil: TimeInterval?
    var catchingUp = false
    /// `out` was reported (`Event.transferred`).
    var outReported = false
    var phase: Phase = .offered
    var acked: UInt64 = 0
    var outTimer: DispatchWorkItem?
    var pumpScheduled = false
    var inc: FileIncoming?
    var stopped = false
    let kept: KeptTransfers
    /// The other side. nil = nothing goes on after this connection.
    var who: FilePeer? { lock.withLock { whoValue } }
    private var whoValue: FilePeer?
    /// Viewer: the host's `FileCaps` flags.
    var peerFlags: UInt32 = 0
    /// Viewer: the host was asked about the transfer that it sends, and didn't answer yet.
    var asked = false
    var askTimer: DispatchWorkItem?
    /// How long the viewer waits before it asks a host again that said "not now".
    public var askAgain: Double = 5
    var toldWhy = false
    let lock = NSLock()
    var progressSnapshot: [Progress] = []

    public init(config: Config) {
        self.config = config
        kept = config.kept
    }

    deinit { if let who, !stopped { kept.left(who) } }

    /// Who the other side turned out to be.
    public func identify(_ peer: FilePeer) {
        queue.async { [self] in
            guard who == nil, !stopped else { return }
            lock.withLock { whoValue = peer }
            kept.entered(peer)
            if peerFlags != 0 { ask() }  // its caps were faster
        }
    }

    /// Thread-safe snapshot of active transfers.
    public var progress: [Progress] { lock.lock(); defer { lock.unlock() }; return progressSnapshot }
    public var busy: Bool { queue.sync { out != nil || inc != nil || !pending.isEmpty } }

    /// Something waits to go on. Any thread.
    var waits: Bool { who.map(kept.waits) ?? false }

    func publishProgress() {
        var p: [Progress] = []
        if let o = out { p.append(Progress(incoming: false, files: o.fileCount, done: acked, total: o.total)) }
        if let i = inc { p.append(Progress(incoming: true, files: i.fileCount, done: i.received, total: i.total)) }
        lock.lock(); progressSnapshot = p; lock.unlock()
    }

    /// `config.peer` at the start of a sentence.
    var peerCapitalized: String { config.peer.prefix(1).uppercased() + config.peer.dropFirst() }

    /// Why the other side stopped, in its words if it gave any: one short line, safe to show and log.
    func said(_ reason: UInt8, _ detail: String) -> String {
        let d = LogText.oneLine(detail, max: 300).trimmingCharacters(in: .whitespaces)
        return d.isEmpty ? FileStatus.text(reason) : d
    }

    func ours(_ id: UInt32) -> Bool { id != 0 && FileOffers.isHostId(id) == config.hostRole }

    // MARK: Public API (any thread)

    var queuedChunkBytes: UInt64 = 0
    var overflowed = false
    /// Offers handed to `queue` but not yet answered (under `lock`). A sender runs one transfer
    /// at a time, so more than a couple means it ignores that: extra offers are dropped instead
    /// of queueing up (each can carry a large file list). Matches the Windows receiver.
    var pendingOffers = 0
    public static let maxPendingOffers = 2

    public func handle(_ m: FileMessage) {
        // Bound memory against a peer that ignores the ack window: chunks wait on `queue`.
        if case let .chunk(id, _, _, data) = m {
            lock.lock()
            let n = UInt64(data.count)
            let drop = overflowed || queuedChunkBytes + n > FileMessage.receiveQueueMax
            let first = drop && !overflowed
            if drop { overflowed = true } else { queuedChunkBytes += n }
            lock.unlock()
            if first {
                queue.async { [self] in
                    guard let i = inc, i.id == id else { return }
                    step(i) { throw FileFailure(FileStatus.protocolError, "the sender ignored flow control") }
                }
            }
            if drop { return }
            queue.async { [self] in
                lock.lock(); queuedChunkBytes -= n; lock.unlock()
                if !stopped { handleOnQueue(m) }
            }
            return
        }
        if case let .offer(id, _, _) = m {
            lock.lock()
            let full = pendingOffers >= Self.maxPendingOffers
            if !full { pendingOffers += 1 }
            lock.unlock()
            if full { NSLog("glide: files: dropping offer %08x: the peer sent offers faster than they can be answered", id); return }
            queue.async { [self] in
                defer { lock.lock(); pendingOffers -= 1; lock.unlock() }
                if !stopped { handleOnQueue(m) }
            }
            return
        }
        queue.async { [self] in if !stopped { handleOnQueue(m) } }
    }

    /// `withheld`: for files that the other side asked for (`FilePull`), asked on `queue`. The file that
    /// is on its way when it gives a reason may finish, the next one isn't started.
    public func sendItems(_ urls: [URL], held: DropFolder? = nil, withheld: Withheld? = nil) {
        queue.async { [self] in
            guard !stopped, !urls.isEmpty else { return }
            pending.append((FileItems(urls: urls, held: held), withheld))
            startNext()
        }
    }

    /// Cancel everything. Calls `done(true)` if anything was active.
    public func cancelAll(_ done: ((Bool) -> Void)? = nil) {
        queue.async { [self] in
            let any = out != nil || inc != nil || !pending.isEmpty
            pending.removeAll()
            if let o = out { send(.cancel(id: o.id, reason: FileStatus.cancelled, detail: "cancelled by the user"), false); finishOut(.failed("File transfer cancelled")) }
            if let i = inc { send(.cancel(id: i.id, reason: FileStatus.cancelled, detail: "cancelled by the user"), false); endIncoming(i); onEvent(.failed("File transfer cancelled")) }
            // The host drops its half too. (A host's viewers may still come back.)
            let waiting = config.hostRole ? [] : kept.forget(who)
            for id in waiting { send(.cancel(id: id, reason: FileStatus.cancelled, detail: "cancelled by the user"), false) }
            if !waiting.isEmpty { onEvent(.failed("File transfer cancelled")) }
            publishProgress()
            done?(any || !waiting.isEmpty)
        }
    }

    /// The session is over. `lost`: not on purpose, so what runs is kept, if the other side can go on
    /// with it (§6.9). Else everything ends, also what was kept (partial files are deleted). `done` runs
    /// once everything sent and received was reported.
    public func stop(lost: Bool = false, _ done: (() -> Void)? = nil) {
        let epoch = kept.epoch
        queue.async { [self] in
            defer { done?() }
            guard !stopped else { return }
            stopped = true
            outTimer?.cancel(); askTimer?.cancel()
            var had = out != nil || inc != nil || (!config.hostRole && !pending.isEmpty)
            reportOut()
            if lost, let who, config.hostRole || peerFlags & FileMessage.capsResume != 0 {
                if let o = out {
                    if phase == .offered {
                        pending.insert((outItems, nil), at: 0)  // offered anew
                    } else {
                        o.pause()
                        kept.put(KeptTransfers.Out(who: who, og: o, copied: outWithheld != nil, until: outUntil ?? kept.deadline), epoch: epoch)
                    }
                }
                if let i = inc {
                    reportIncoming(i)
                    kept.put(KeptTransfers.In(who: who, inc: i, until: kept.deadline), epoch: epoch)
                }
                // (What a host was asked for, the viewer asks for again.)
                if !config.hostRole { kept.put(waiting: pending.map(\.items), for: who, epoch: epoch) }
                if had { onEvent(.paused) }
            } else {
                if let i = inc { endIncoming(i) }
                // A viewer has one host at a time. A host's other viewers may still come back.
                if let who { had = !kept.forget(config.hostRole ? who : nil).isEmpty || had }
                if had { onEvent(.failed(KeptTransfers.lost)) }
            }
            out = nil; inc = nil
            pending.removeAll()
            if let who { kept.left(who) }
            publishProgress()
        }
    }

    // MARK: Queue

    func handleOnQueue(_ m: FileMessage) {
        switch m {
        case let .caps(flags, total, n):
            peerLimits = flags & FileMessage.capsReceive != 0 ? FileLimits(maxTotalBytes: total, maxFiles: Int(n)) : nil
            peerFlags = flags
            ask()
        case let .resume(id, offer, index, offset): if config.hostRole, id != 0 { onResume(id: id, offer: offer, index: index, offset: offset) }
        case let .resumeAt(id, status, detail, index, offset): if !config.hostRole { onResumeAt(id: id, status: status, detail: detail, index: index, offset: offset) }
        case let .offer(id, total, files): onOffer(id: id, total: total, files: files)
        case let .chunk(id, index, offset, data):
            guard let i = inc, i.id == id else { return }  // late chunk of a cancelled transfer
            step(i) { try i.chunk(index: index, offset: offset, data: data); return nil }
        case let .end(id, index, sha):
            guard let i = inc, i.id == id else { return }
            step(i) { try i.end(index: index, sha256: sha) }
        case let .cancel(id, reason, detail) where !ours(id):
            guard let i = inc, i.id == id else {
                if let who, let k = kept.takeIn(who, where: { $0.id == id }) { kept.over(k) }
                return
            }
            endIncoming(i); publishProgress()
            onEvent(.failed("\(peerCapitalized) stopped sending files (\(said(reason, detail)))"))
        case let .cancel(id, reason, detail):
            guard let o = out, o.id == id else {
                if let who { _ = kept.takeOut(who) { $0.id == id } }
                return
            }
            finishOut(.failed("File transfer stopped by \(config.peer) (\(said(reason, detail)))"))
        case let .answer(id, st, detail):
            guard let o = out, o.id == id, phase == .offered else { return }
            if st == FileStatus.ok {
                phase = .sending
                outTimer?.cancel(); outTimer = nil
                armStallTimeout()
                onEvent(.started(incoming: false, files: o.fileCount, bytes: o.total))
                pump()
            } else {
                finishOut(.failed("Files not sent: \(config.peer) declined (\(FileStatus.text(st))\(detail.isEmpty ? "" : " — " + said(st, detail)))"))
            }
        case let .ack(id, n):
            guard let o = out, o.id == id else { return }
            let before = acked
            acked = max(acked, min(n, o.sent))
            if acked > before, phase == .sending { armStallTimeout() }
            publishProgress()
            pump()
        case let .done(id, _):
            guard let o = out, o.id == id else { return }
            guard o.filesSent == o.fileCount else {
                send(.cancel(id: id, reason: FileStatus.protocolError, detail: "not everything was sent yet"), false)
                return finishOut(.failed("File transfer stopped: \(config.peer) confirmed it too early"))
            }
            finishOut(.sent(files: o.fileCount, bytes: o.total))
        case .pull, .pullResult: break  // handled by the session (pasteboard) / viewer
        case .clip, .clipList, .clipListing, .clipFetch: break  // FileClipHost
        }
    }

    func onOffer(id: UInt32, total: UInt64, files: [FileEntry]) {
        let answer = { (st: UInt8, d: String) in self.send(.answer(id: id, status: st, detail: d), false) }
        if config.hostRole, let who {
            // The viewer would have asked for the old one first.
            if let k = kept.takeIn(who) { kept.over(k) }
            kept.offered(who, id: id)
        }
        guard config.receive else { return answer(FileStatus.declined, "receiving files is turned off on that Mac") }
        guard inc == nil else { return answer(FileStatus.busy, "another transfer is in progress") }
        // No incoming transfer is active: a new one starts with a clean flow-control state (never
        // cleared while one runs, so an offer can't re-arm a sender that ignored the window).
        lock.lock(); overflowed = false; lock.unlock()
        switch FileOffers.validate(id: id, total: total, files: files, limits: config.limits, fromHost: !config.hostRole) {
        case let .failure(f):
            answer(f.status, f.detail)
            onEvent(.failed("Refused files from \(config.peer): \(f.detail)"))
        case let .success(rel):
            do {
                inc = try FileIncoming(id: id, root: config.downloadDir, entries: files, rel: rel, mark: config.mark)
                answer(FileStatus.ok, "")
                publishProgress()
                onEvent(.started(incoming: true, files: files.count, bytes: total))
            } catch {
                answer(FileStatus.io, "cannot create the download folder: \(error.localizedDescription)")
                onEvent(.failed("Cannot save files to \(config.downloadDir.path): \(error.localizedDescription)"))
            }
        }
    }

    func step(_ i: FileIncoming, _ f: () throws -> URL?) {
        do {
            _ = try f()
            send(.ack(id: i.id, bytes: i.received), false)
            if i.allDone {
                try i.syncToDisk()
                // Before it is said: the answer to a `resume` that comes if it gets lost.
                if config.hostRole, let who { kept.finish(who, id: i.id, offer: i.fingerprint, files: i.fileCount) }
                send(.done(id: i.id, files: UInt32(i.fileCount)), false)
                endIncoming(i)
                publishProgress()
                onEvent(.received(files: i.fileCount, bytes: i.total, dir: i.root, items: i.saved))
            } else {
                publishProgress()
            }
        } catch {
            let f = error as? FileFailure ?? FileFailure(FileStatus.io, "\(error)")
            send(.cancel(id: i.id, reason: f.status, detail: f.detail), false)
            endIncoming(i)
            publishProgress()
            onEvent(.failed("File transfer failed: \(f.detail)"))
        }
    }

    /// The incoming transfer is over: reports the files that arrived, all of them or not. (Those
    /// that did stay on disk.)
    func endIncoming(_ i: FileIncoming) {
        i.abort()
        inc = nil
        reportIncoming(i)
    }

    /// Reports what arrived on this connection.
    func reportIncoming(_ i: FileIncoming) {
        if let t = i.takeTransferred() { onEvent(.transferred(incoming: true, t)) }
    }

    // MARK: Going on after a lost connection (§6.9)

    /// Viewer: asks the host about what earlier connections left, then sends what waited.
    func ask() {
        askTimer?.cancel(); askTimer = nil
        guard !config.hostRole, !stopped, let who else { return }
        if kept.others(who) { return askLater(0.05) }  // the last connection is still being put away
        let can = { [self] (flags: UInt32) in peerFlags & flags == flags }
        if !can(FileMessage.capsResume | FileMessage.capsSend) {
            if let k = kept.takeIn(who) { kept.over(k) }
        } else if !asked, let m = kept.withIn(who, { FileMessage.resume(id: $0.id, offer: $0.fingerprint, index: $0.position.index, offset: $0.position.offset) }) {
            if inc != nil {
                askLater(askAgain)  // one at a time
            } else {
                asked = true
                send(m, false)
            }
        }
        if out == nil, let k = kept.takeOut(who) {
            if can(FileMessage.capsResume | FileMessage.capsReceive) {
                out = k.og; outWithheld = nil; outReported = true; outUntil = k.until; outItems = FileItems(); phase = .asked; acked = k.og.sent
                send(.resume(id: k.og.id, offer: k.og.offer.fingerprint, index: 0, offset: 0), false)
                armTimeout(60, "\(config.peer) didn't answer")
            } else {
                kept.over(k)
            }
        }
        pending.insert(contentsOf: kept.takeWaiting(who).map { ($0, nil) }, at: 0)
        publishProgress()
        startNext()
    }

    func askLater(_ s: Double) {
        askTimer?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.ask() }
        askTimer = w
        queue.asyncAfter(deadline: .now() + s, execute: w)
    }

    /// `out` goes on at the position it was given.
    func goOnSending(_ o: FileOutgoing) {
        outTimer?.cancel(); outTimer = nil
        outReported = false
        acked = max(acked, o.sent)
        phase = .sending
        publishProgress()
        onEvent(.goesOn(incoming: false, files: o.fileCount, bytes: o.total))
        armStallTimeout()
        pump()
    }

    func goOnReceiving(_ i: FileIncoming) {
        lock.lock(); overflowed = false; lock.unlock()
        inc = i
        publishProgress()
        onEvent(.goesOn(incoming: true, files: i.fileCount, bytes: i.total))
    }

    /// Host: the viewer is back and wants a transfer to go on.
    func onResume(id: UInt32, offer: Data, index: UInt32, offset: UInt64) {
        let answer = { (st: UInt8, d: String, i: UInt32, o: UInt64) in self.send(.resumeAt(id: id, status: st, detail: d, index: i, offset: o), false) }
        guard let who else { return answer(FileStatus.nothing, "", 0, 0) }
        if ours(id) {
            guard out == nil else { return answer(FileStatus.later, "", 0, 0) }
            guard let k = kept.takeOut(who, where: { $0.id == id && $0.offer.fingerprint == offer }) else {
                return answer(kept.others(who) ? FileStatus.later : FileStatus.nothing, "", 0, 0)
            }
            // Going on is a new request, so what is allowed now counts.
            guard config.send, config.sendCopied || !k.copied else {
                answer(FileStatus.declined, "", 0, 0)
                return kept.over(k)
            }
            // A locked Mac keeps what was copied on it.
            if k.copied, let why = withheldCopied.map({ $0() }) ?? "" {
                kept.put(k, epoch: kept.epoch)
                return answer(FileStatus.later, why, 0, 0)
            }
            guard k.og.goOn(index: index, offset: offset) else { return answer(FileStatus.protocolError, "bad position", 0, 0) }
            out = k.og; outWithheld = k.copied ? withheldCopied : nil; outUntil = nil; outItems = FileItems(); acked = k.og.sent
            answer(FileStatus.ok, "", index, offset)
            goOnSending(k.og)
        } else {
            if let n = kept.wasFinished(who, id: id, offer: offer) {
                answer(FileStatus.ok, "", UInt32(n), 0)
                send(.done(id: id, files: UInt32(n)), false)
                return
            }
            guard let k = kept.takeIn(who, where: { $0.id == id && $0.fingerprint == offer }) else {
                return answer(kept.others(who) ? FileStatus.later : FileStatus.nothing, "", 0, 0)
            }
            guard inc == nil, config.receive else {
                answer(FileStatus.declined, "", 0, 0)
                return kept.over(k)
            }
            let at = k.inc.position
            answer(FileStatus.ok, "", at.index, at.offset)
            goOnReceiving(k.inc)
        }
    }

    /// Viewer: the host's answer.
    func onResumeAt(id: UInt32, status: UInt8, detail: String, index: UInt32, offset: UInt64) {
        guard let who else { return }
        let bad = { self.send(.cancel(id: id, reason: FileStatus.protocolError, detail: "bad position"), false) }
        if ours(id) {
            guard let o = out, o.id == id, phase == .asked else { return }
            switch status {
            case FileStatus.ok:
                guard o.goOn(index: index, offset: offset) else {
                    bad()
                    return finishOut(.failed("File transfer failed: bad position"))
                }
                outUntil = nil
                goOnSending(o)
            case FileStatus.later:
                outTimer?.cancel(); outTimer = nil
                kept.put(KeptTransfers.Out(who: who, og: o, copied: false, until: outUntil ?? kept.deadline), epoch: kept.epoch)
                out = nil
                publishProgress()
                later(detail)
            default:
                finishOut(.failed(KeptTransfers.lost))
            }
        } else {
            asked = false
            if status == FileStatus.later { return later(detail) }
            guard let k = kept.takeIn(who, where: { $0.id == id }) else { return }
            guard status == FileStatus.ok else { return kept.over(k) }
            guard inc == nil, k.inc.position == (index, offset) else {
                bad()
                return kept.over(k)
            }
            goOnReceiving(k.inc)
        }
    }

    /// The host can't go on right now.
    private func later(_ why: String) {
        askLater(askAgain)
        // Said once for each connection.
        if !toldWhy, !why.isEmpty { toldWhy = true; onEvent(.info(said(FileStatus.later, why))) }
    }

    func startNext() {
        guard out == nil, !stopped, !pending.isEmpty else { return }
        // What an earlier connection left goes first.
        if !config.hostRole, let who, kept.hasOut(who) { return }
        let (items, withheld) = pending.removeFirst()
        guard let peer = peerLimits else {
            onEvent(.failed("\(peerCapitalized) doesn't accept files"))
            return startNext()
        }
        let c: FileCollection
        switch FileCollector.collect(items.urls, limits: config.limits.min(peer)) {
        case let .failure(f): onEvent(.failed("Files not sent: \(f.detail)")); return startNext()
        case let .success(x): c = x
        }
        if !c.skipped.isEmpty { onEvent(.info("Skipped \(FileOffers.fileText(c.skipped.count)) (links or special files): \(c.skipped.joined(separator: ", "))")) }
        if c.files.isEmpty { onEvent(.failed("Nothing to send (only empty folders or links)")); return startNext() }
        if let why = withheld?() {
            // It was told that an offer follows. There is no transfer yet that could be cancelled.
            send(.pullResult(status: FileStatus.declined, detail: why), false)
            return startNext()
        }
        let id = (config.hostRole ? FileMessage.hostIdBit : 0) | kept.nextId()
        let o = FileOutgoing(id: id, c)
        o.held = items.held
        out = o; outItems = items; outUntil = nil; outWithheld = withheld; outReported = false; phase = .offered; acked = 0
        publishProgress()
        send(o.offer, false)
        armTimeout(60, "\(config.peer) didn't answer")
    }

    func armTimeout(_ s: Double, _ why: String) {
        outTimer?.cancel()
        let id = out?.id
        let w = DispatchWorkItem { [weak self] in
            guard let self, let o = self.out, o.id == id else { return }
            self.send(.cancel(id: o.id, reason: FileStatus.cancelled, detail: "timed out"), false)
            self.finishOut(.failed("File transfer timed out (\(why))"))
        }
        outTimer = w
        queue.asyncAfter(deadline: .now() + s, execute: w)
    }

    /// While sending: fails the transfer when the receiver acknowledges nothing for
    /// `stallTimeout` while data is outstanding. Progress (a chunk sent, an acknowledgement that
    /// moves) only records the time; one check per transfer reschedules itself. A pause on our
    /// side (video backlog, nothing unacknowledged) counts as progress.
    public var stallTimeout: Double = 60
    var lastProgress = DispatchTime.now()
    var stallCheckId: UInt32?

    func armStallTimeout() {
        guard let o = out else { return }
        lastProgress = .now()
        if stallCheckId != o.id {
            stallCheckId = o.id
            scheduleStallCheck(o.id, after: stallTimeout)
        }
    }

    func scheduleStallCheck(_ id: UInt32, after s: Double) {
        queue.asyncAfter(deadline: .now() + s) { [weak self] in self?.stallCheck(id) }
    }

    func stallCheck(_ id: UInt32) {
        guard stallCheckId == id else { return }
        guard let o = out, o.id == id, phase == .sending else { stallCheckId = nil; return }
        let idle = Double(DispatchTime.now().uptimeNanoseconds &- lastProgress.uptimeNanoseconds) / 1e9
        if idle < stallTimeout { return scheduleStallCheck(id, after: stallTimeout - idle) }
        if o.sent <= acked { lastProgress = .now(); return scheduleStallCheck(id, after: stallTimeout) }
        stallCheckId = nil
        send(.cancel(id: o.id, reason: FileStatus.cancelled, detail: "timed out"), false)
        finishOut(.failed("File transfer timed out (\(config.peer) stopped acknowledging)"))
    }

    func finishOut(_ e: Event) {
        outTimer?.cancel(); outTimer = nil
        reportOut()
        out = nil; outUntil = nil
        publishProgress()
        onEvent(e)
        startNext()
    }

    /// Reports what was sent, once.
    func reportOut() {
        guard let o = out, !outReported else { return }
        outReported = true
        for t in o.transferred { onEvent(.transferred(incoming: false, t)) }
    }

    /// Send chunks while the ack window and the connection's backlog allow.
    func pump() {
        guard let o = out, phase == .sending else { return }
        while o.sent - min(acked, o.sent) + UInt64(FileMessage.chunkMax) <= FileMessage.sendWindow {
            guard canSendBulk() else {
                // Video backlog: retry shortly (chunks only use spare capacity).
                if !pumpScheduled {
                    pumpScheduled = true
                    queue.asyncAfter(deadline: .now() + .milliseconds(3)) { [weak self] in self?.pumpScheduled = false; self?.pump() }
                }
                return
            }
            if o.startsFile, let why = outWithheld?() {
                send(.cancel(id: o.id, reason: FileStatus.declined, detail: why), false)
                return finishOut(.info("the rest wasn't sent: \(why)"))  // nobody here did anything: no notice
            }
            do {
                // What the other side has already is only read, a piece at a time so that it can be cancelled.
                if catchingUp { return }
                if try o.catchUp() {
                    catchingUp = true
                    queue.async { [weak self] in self?.catchingUp = false; self?.pump() }
                    return
                }
                guard let m = try o.next() else {
                    reportOut()  // everything is out, whether or not the other side ever says it is done
                    phase = .waitDone
                    armTimeout(120, "no confirmation from \(config.peer)")
                    return
                }
                if case .chunk = m { send(m, true) } else { send(m, false) }
                armStallTimeout()
            } catch {
                let f = error as? FileFailure ?? FileFailure(FileStatus.io, "\(error)")
                send(.cancel(id: o.id, reason: f.status, detail: f.detail), false)
                return finishOut(.failed("File transfer failed: \(f.detail)"))
            }
        }
    }
}

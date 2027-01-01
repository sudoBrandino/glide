import Foundation

/// What a viewer may see of this Mac's folders (PROTOCOL.md §15.2, §15.3). The viewer never sends a path: it names
/// things by the numbers that a listing gave them, on its own connection. Every use of a number is checked again, on
/// the open folder or file and not on its path. Nothing here reads a file's contents.
public final class HostFolders: @unchecked Sendable {
    /// Where looking starts, and what is never shown.
    public struct Places {
        /// Home, Desktop, …, and the disks.
        public var starts: [(name: String, url: URL)]
        /// Glide's own folders with settings and keys.
        public var own: [URL]
        /// Folders that are shown but never opened.
        public var closed: [URL]
        public init(starts: [(name: String, url: URL)], own: [URL], closed: [URL] = []) { self.starts = starts; self.own = own; self.closed = closed }

        /// The person's own folders, then this Mac's disks.
        public static func here(own: [URL]) -> Places {
            let f = FileManager.default, home = f.homeDirectoryForCurrentUser
            let folders: [(String, FileManager.SearchPathDirectory)] = [("Desktop", .desktopDirectory), ("Documents", .documentDirectory), ("Downloads", .downloadsDirectory)]
            let mine = folders.compactMap { name, d in f.urls(for: d, in: .userDomainMask).first.map { (name: name, url: $0) } }
            // What other apps keep for themselves. It is no use to people, and macOS may ask about it again and again.
            let closed = ["Containers", "Group Containers"].map { home.appendingPathComponent("Library/\($0)", isDirectory: true) }
            return Places(starts: [(name: "Home", url: home)] + mine + HostDisks.disks(), own: own, closed: closed)
        }
    }

    /// A folder or file that passed the checks. It stays the same one for as long as this lives, whatever happens to
    /// its name.
    public final class Opened {
        let fd: Int32
        let st: stat
        /// Where it was at that moment, without links.
        public let real: String
        public var isDir: Bool { st.st_mode & S_IFMT == S_IFDIR }
        /// A path that leads to this very folder.
        public var path: String { HostDisks.through(fd, st, real) }
        init(fd: Int32, st: stat, real: String) { self.fd = fd; self.st = st; self.real = real }
        deinit { close(fd) }
    }

    /// A status of §6.5.
    struct Refused: Error, Equatable {
        var status: UInt8
        init(_ status: UInt8) { self.status = status }
        static func because(_ e: Int32) -> Refused {
            switch e {
            // ELOOP: a link, where none was.
            case ENOENT, ENOTDIR, ELOOP: Refused(FileStatus.nothing)
            // EPERM: macOS, or the person whom it asked.
            case EACCES, EPERM: Refused(FileStatus.noAccess)
            case ENOSPC, EDQUOT: Refused(FileStatus.noSpace)
            default: Refused(FileStatus.io)
            }
        }
    }

    /// Numbers that are kept. When there are more, the oldest listings go.
    var idsMax = 200_000
    /// Entries of one listing.
    var listedMax = 100_000
    /// One part of a listing: entries, and bytes of the whole message.
    static let partEntries = 1000, partBytes = 250 << 10
    /// Links on the way to one thing.
    private static let linksMax = 40

    /// A folder called "glide" with one of these in it has Glide's keys, wherever it is: a snapshot, a backup, the home
    /// folder of another account or system.
    static let keys = ["host-key", "viewer-key", "cloud-host.json", "cloud-viewer.json",
                       // On a PC.
                       "host-identity.key", "host-identity.dpapi", "identity.key", "identity.dpapi", "cloud-host.dpapi", "cloud-viewer.dpapi"]

    private struct Item {
        /// As it is on the disk. A starting point: its whole path.
        var name: String
        var kind: FolderEntry.Kind
    }

    /// One part of a listing. Its numbers follow each other.
    private struct Part {
        var first: UInt32
        /// nil: the starting points.
        var dir: String?
        var items: [Item]
    }

    private let places: Places
    private let lock = NSLock()
    private var next: UInt32 = 1, parts: [Part] = [], count = 0

    public init(_ places: Places) { self.places = places }

    // MARK: Paths

    /// Between the slashes. Not by `Character`: a name can start with a mark that would join the slash.
    static func parts(_ path: String) -> [String] { path.utf8.split(separator: UInt8(ascii: "/")).map { String(Substring($0)) } }

    /// As most disks of a Mac compare names: without regard to case.
    static func inside(_ path: String, _ of: String) -> Bool {
        let p = parts(path), o = parts(of)
        return p.count >= o.count && zip(p, o).allSatisfy { $0 == $1 || $0.compare($1, options: .caseInsensitive) == .orderedSame }
    }

    private static func join(_ dir: String, _ name: String) -> String { dir.utf8.last == UInt8(ascii: "/") ? dir + name : dir + "/" + name }

    /// Where `path` leads, with all links on the way resolved, and the last one if `last`. It stops before it touches
    /// anything on the network: a computer there may be gone, or be one that wants a password. Nor does it look into one
    /// of `closed`.
    private static func resolve(_ path: String, last: Bool, _ mounts: HostDisks.Mounts, _ closed: Set<ID>) throws -> String {
        guard path.utf8.first == UInt8(ascii: "/") else { throw Refused(FileStatus.noAccess) }
        var at: [String] = [], todo = Array(parts(path).reversed()), links = 0
        func whole(_ p: [String]) -> String { "/" + p.joined(separator: "/") }
        guard !mounts.away("/") else { throw Refused(FileStatus.noAccess) }
        while let name = todo.popLast() {
            if name == "." { continue }
            if name == ".." { _ = at.popLast(); continue }
            let to = whole(at + [name])
            guard !mounts.away(to) else { throw Refused(FileStatus.noAccess) }
            var st = stat()
            guard lstat(to, &st) == 0 else { throw Refused.because(errno) }
            guard !closed.contains(ID(st)) else { throw Refused(FileStatus.noAccess) }
            if st.st_mode & S_IFMT != S_IFLNK || (todo.isEmpty && !last) { at.append(name); continue }
            links += 1
            guard links <= linksMax else { throw Refused(FileStatus.nothing) }
            var buf = [CChar](repeating: 0, count: 4096)
            let n = readlink(to, &buf, buf.count)
            guard n > 0 else { throw Refused.because(errno) }
            let target = String(decoding: buf.prefix(n).map(UInt8.init(bitPattern:)), as: UTF8.self)
            if target.utf8.first == UInt8(ascii: "/") { at = [] }
            todo += parts(target).reversed()
        }
        return whole(at)
    }

    /// Which file or folder it is, whatever path leads to it.
    struct ID: Hashable {
        let dev: dev_t, ino: ino_t
        init(_ st: stat) { dev = st.st_dev; ino = st.st_ino }
        init?(_ path: String) {
            var st = stat()
            guard lstat(path, &st) == 0 else { return nil }
            self.init(st)
        }
    }

    // Include interrupted writes and backup suffixes, even outside a folder called Glide.
    private static func signingKey(_ name: String) -> Bool {
        let plain = name.hasPrefix(".") ? name.dropFirst() : name[...]
        return plain.prefix(OwnSigningKey.prefix.count).lowercased() == OwnSigningKey.prefix
    }

    // An entry ends where its name does. Don't copy the whole d_name field.
    private static func entryName(_ entry: UnsafePointer<dirent>) -> String {
        String(cString: UnsafeRawPointer(entry).advanced(by: MemoryLayout<dirent>.offset(of: \.d_name)!).assumingMemoryBound(to: CChar.self))
    }

    // Scan Downloads/Glide just once per request. The file name itself is
    // checked on every access, even for a file that appeared after the scan.
    final class SigningFolders {
        private let lock = NSLock()
        private var scanned: [String: Bool] = [:]

        func hasKeys(_ dir: String) -> Bool {
            guard let n = parts(dir).last, n.compare("glide", options: .caseInsensitive) == .orderedSame else { return false }
            if keys.contains(where: { ID(join(dir, $0)) != nil }) { return true }
            lock.lock()
            defer { lock.unlock() }
            if let found = scanned[dir] { return found }
            guard let d = opendir(dir) else { return false }
            defer { closedir(d) }
            while let entry = readdir(d) {
                if signingKey(entryName(entry)) {
                    scanned[dir] = true
                    return true
                }
            }
            scanned[dir] = false
            return false
        }
    }

    /// The state of this Mac for one request.
    struct Look {
        let signingFolders: SigningFolders
        let mounts = HostDisks.Mounts.now()
        let starts: [String]
        var own: [String]
        /// Glide's own folders and what is in them, whatever path leads there.
        let ownIDs: Set<ID>
        /// `Places.closed`, whatever path leads there.
        let closed: Set<ID>

        /// The places aren't opened for this: macOS would ask the person here about Desktop, Documents and Downloads
        /// before anybody wants to see them.
        init(_ places: Places, signingFolders: SigningFolders = SigningFolders()) {
            self.signingFolders = signingFolders
            let m = mounts, c = Set(places.closed.compactMap { ID($0.path) })
            closed = c
            starts = places.starts.compactMap { try? resolve($0.url.path, last: true, m, c) }
            // One that isn't there yet can appear under this name.
            own = places.own.flatMap { url -> [String] in
                let to = (try? resolve(url.path, last: true, m, c)) ?? url.path, fd = HostDisks.open(to, folder: true)
                guard fd >= 0 else { return [to] }
                defer { close(fd) }
                return [to, HostDisks.real(fd) ?? to]
            }
            ownIDs = Set(own.filter { !m.away($0) }.flatMap { o in
                ([o] + ((try? FileManager.default.contentsOfDirectory(atPath: o)) ?? []).map { join(o, $0) }).compactMap { ID($0) }
            })
        }

        /// What is open and is at `real` may be seen: neither its path nor what it is and what it is in are Glide's own.
        /// A folder can have a second path, with a mount of its own.
        func may(_ st: stat, _ real: String) -> Bool {
            guard allowed(real), !ownIDs.contains(ID(st)) else { return false }
            var p = "/"
            for name in [""] + parts(real) {
                if !name.isEmpty { p = join(p, name) }
                if signingFolders.hasKeys(p) || ID(p).map(ownIDs.contains) ?? false { return false }
            }
            return true
        }

        func isOwn(_ path: String) -> Bool { own.contains { inside(path, $0) } }

        /// `real` has no links in it.
        func allowed(_ real: String) -> Bool {
            !mounts.away(real) && !isOwn(real) && !signingKey(parts(real).last ?? "") && starts.contains { inside(real, $0) }
        }

        /// `last`: what a link leads to, else not the link itself either. `folder`: it was listed as one.
        func open(_ path: String, last: Bool, folder: Bool) throws -> Opened {
            let to = try resolve(path, last: last, mounts, closed)
            // First by its name: what isn't shown isn't even opened.
            guard allowed(to) else { throw Refused(FileStatus.noAccess) }
            return try open(resolved: to, folder: folder)
        }

        func open(resolved to: String, folder: Bool) throws -> Opened {
            if folder, let id = ID(to), closed.contains(id) { throw Refused(FileStatus.noAccess) }
            let fd = HostDisks.open(to, folder: folder)
            guard fd >= 0 else { throw Refused.because(errno) }
            // From here on it is about what is open.
            var st = stat()
            guard fstat(fd, &st) == 0, st.st_nlink > 0, let real = HostDisks.real(fd) else { close(fd); throw Refused(FileStatus.nothing) }
            let o = Opened(fd: fd, st: st, real: real)
            // Something else has its name now.
            guard st.st_mode & S_IFMT == (folder ? S_IFDIR : S_IFREG) else { throw Refused(FileStatus.nothing) }
            guard may(st, real) else { throw Refused(FileStatus.noAccess) }
            return o
        }

        /// What a listing says about one thing in the open folder `dir`. nil: it isn't shown.
        func entry(_ dir: Opened, _ name: String, hidden: Bool) -> (kind: FolderEntry.Kind, st: stat)? {
            let path = join(dir.real, name)
            var st = stat()
            guard !signingKey(name), !isOwn(path), fstatat(dir.fd, name, &st, AT_SYMLINK_NOFOLLOW) == 0, hidden || !HostDisks.hidden(name, st) else { return nil }
            if ownIDs.contains(ID(st)) || (st.st_mode & S_IFMT == S_IFDIR && signingFolders.hasKeys(path)) { return nil }
            switch st.st_mode & S_IFMT {
            case S_IFLNK:
                var there = stat()
                guard let to = try? resolve(path, last: true, mounts, closed), allowed(to), !signingFolders.hasKeys(to), lstat(to, &there) == 0, !ownIDs.contains(ID(there)) else { return (.other, st) }
                switch there.st_mode & S_IFMT {
                case S_IFDIR: return (.linkToFolder, there)
                case S_IFREG: return (.linkToFile, there)
                default: return (.other, there)
                }
            case S_IFDIR: return (mounts.away(path) || closed.contains(ID(st)) ? .other : .folder, st)
            case S_IFREG: return (.file, st)
            default: return (.other, st)
            }
        }
    }

    // MARK: Numbers

    /// Gives numbers to `items`, which follow each other. nil: there are no more numbers.
    private func number(_ dir: String?, _ items: [Item]) -> UInt32? {
        lock.withLock {
            let first = next, (after, over) = first.addingReportingOverflow(UInt32(items.count))
            guard !over else { return nil }
            next = after
            guard !items.isEmpty else { return first }
            count += items.count
            parts.append(Part(first: first, dir: dir, items: items))
            while count > idsMax, parts.count > 1 { count -= parts.removeFirst().items.count }
            return first
        }
    }

    private func named(_ id: UInt32) -> (path: String, name: String, kind: FolderEntry.Kind)? {
        lock.withLock {
            guard let p = parts.last(where: { $0.first <= id }), Int(id - p.first) < p.items.count else { return nil }
            let i = p.items[Int(id - p.first)]
            return (p.dir.map { Self.join($0, i.name) } ?? i.name, i.name, i.kind)
        }
    }

    private func open(_ look: Look, _ id: UInt32) throws -> (Opened, name: String) {
        guard let n = named(id) else { throw Refused(FileStatus.nothing) }
        let link: Bool, folder: Bool
        switch n.kind {
        case .folder: (link, folder) = (false, true)
        case .file: (link, folder) = (false, false)
        case .linkToFolder, .start: (link, folder) = (true, true)
        case .linkToFile: (link, folder) = (true, false)
        case .other: throw Refused(FileStatus.noAccess)
        }
        let o = try look.open(n.path, last: link, folder: folder)
        return (o, Self.shown(n.kind == .start ? Self.parts(n.path).last ?? "" : n.name))
    }

    /// The same letters in the listing and in the offer, however the disk writes them.
    private static func shown(_ name: String) -> String { name.precomposedStringWithCanonicalMapping }

    // MARK: Requests

    /// The folder with this number, to put something into it.
    func folder(_ id: UInt32) throws -> Opened { try folder(Look(places), id) }

    private func folder(_ look: Look, _ id: UInt32) throws -> Opened {
        let o = try open(look, id).0
        guard o.isDir else { throw Refused(FileStatus.nothing) }
        return o
    }

    /// The folders and files with these numbers, to send them: where they are now. They are checked again on the way,
    /// with `mayEnter` and `maySend`. Each has the name that it was listed with: the viewer takes nothing else.
    func picked(_ ids: [UInt32]) throws -> [FilePick.Item] {
        let look = Look(places)
        return try ids.map { id in
            let (o, name) = try open(look, id)
            guard !name.isEmpty else { throw Refused(FileStatus.nothing) }  // the whole disk has no name
            return FilePick.Item(url: URL(fileURLWithPath: o.real, isDirectory: o.isDir), name: name)
        }
    }

    /// May what is in this folder be sent? A folder that is shown can hold some that aren't.
    func mayEnter() -> (URL) -> Bool {
        let look = Look(places)
        // First by its name: one on the network isn't even opened. A link that took its place isn't followed.
        return { look.allowed($0.path) && (try? look.open(resolved: $0.path, folder: true)) != nil }
    }

    /// May this file, which is open, be sent? The disks and folders are looked at again each time: it can be long
    /// after `picked`.
    func maySend() -> (Int32) -> Bool {
        let places = places, signingFolders = SigningFolders()
        return { fd in
            var st = stat()
            guard fstat(fd, &st) == 0, let real = HostDisks.real(fd) else { return false }
            return Look(places, signingFolders: signingFolders).may(st, real)
        }
    }

    /// Makes a folder with this name, or with a number after it if there is one. The name is made safe first.
    func newFolder(in folder: UInt32, _ name: String) throws -> UInt32 {
        let dir = try self.folder(folder)
        guard let safe = try? FileNames.sanitizePath(name.replacingOccurrences(of: "/", with: "_")).first else { throw Refused(FileStatus.badName) }
        for n in 1 ..< 1000 {
            let name = FileNames.withSuffix(safe, n, isDir: true)
            if mkdirat(dir.fd, name, 0o755) == 0 {
                guard let id = number(dir.real, [Item(name: name, kind: .folder)]) else { throw Refused(FileStatus.io) }
                return id
            }
            if errno != EEXIST { throw Refused.because(errno) }
        }
        throw Refused(FileStatus.io)
    }

    /// Reads a folder. `part` gets every part but the last, and says whether to go on. The last one is returned with
    /// the status for all of it. nil: it was stopped.
    func list(_ folder: UInt32, flags: UInt8, part: ([FolderEntry]) -> Bool) -> (status: UInt8, entries: [FolderEntry])? {
        var items: [Item] = [], out: [FolderEntry] = []
        func give(_ dir: String?) -> [FolderEntry]? {
            guard let first = number(dir, items) else { return nil }
            defer { items = []; out = [] }
            for i in out.indices { out[i].id = first + UInt32(i) }
            return out
        }
        let look = Look(places)
        if folder == FolderMessage.start {
            for p in places.starts {
                // Not opened (`Look`).
                var st = stat()
                guard let to = try? Self.resolve(p.url.path, last: true, look.mounts, look.closed), look.allowed(to), !look.signingFolders.hasKeys(to), lstat(to, &st) == 0, st.st_mode & S_IFMT == S_IFDIR else { continue }
                items.append(Item(name: p.url.path, kind: .start))
                out.append(FolderEntry(id: 0, kind: .start, size: 0, mtimeMs: 0, name: p.name))
            }
            return give(nil).map { (FileStatus.ok, $0) } ?? (FileStatus.io, [])
        }
        let dir: Opened
        do { dir = try self.folder(look, folder) } catch { return ((error as? Refused)?.status ?? FileStatus.io, []) }
        let again = dup(dir.fd)
        guard again >= 0, let stream = fdopendir(again) else {
            let e = errno
            if again >= 0 { close(again) }
            return (Refused.because(e).status, [])
        }
        defer { closedir(stream) }
        var bytes = 0, listed = 0
        while true {
            errno = 0
            guard let e = readdir(stream) else {
                // What macOS says no to can be said here only.
                if errno != 0, listed == 0 { return (Refused.because(errno).status, []) }
                break
            }
            let name = Self.entryName(e)
            guard name != ".", name != "..", let (kind, st) = look.entry(dir, name, hidden: flags & FolderMessage.hidden != 0) else { continue }
            if listed == listedMax { return give(dir.real).map { (FileStatus.tooLarge, $0) } ?? (FileStatus.io, []) }
            let shown = Self.shown(name), long = 23 + shown.utf8.count
            if out.count == Self.partEntries || bytes + long > Self.partBytes {
                guard let full = give(dir.real) else { return (FileStatus.io, []) }
                if !part(full) { return nil }
                bytes = 0
            }
            bytes += long
            listed += 1
            items.append(Item(name: name, kind: kind))
            out.append(FolderEntry(id: 0, kind: kind, size: kind == .file || kind == .linkToFile ? UInt64(max(st.st_size, 0)) : 0,
                                   mtimeMs: max(FileCollector.mtimeMs(st), 0), name: shown))
        }
        return give(dir.real).map { (FileStatus.ok, $0) } ?? (FileStatus.io, [])
    }
}

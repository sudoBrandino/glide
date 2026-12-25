import Foundation

/// Items for one transfer.
struct FileItems {
    var urls: [URL] = []
    var held: DropFolder?
    /// Tells the host where they go, with the transfer's id, right before they are offered (§15.4). The folder has
    /// a number on this connection only, so these aren't offered again on another one.
    var into: ((UInt32) -> Void)?
    /// Host: what the viewer picked instead of `urls`, by numbers of this connection.
    var pick: FilePick?
    /// Means something on this connection only.
    var onlyHere: Bool { into != nil || pick != nil }
}

/// What the viewer picked in its window with the files of this Mac (§15.4).
public struct FilePick {
    public struct Item {
        public var url: URL
        /// For the other side: a link's own name, not its target's.
        public var name: String
    }
    public var items: [Item]
    /// Asked before the folders are read and again right before the offer. Throws a `FileFailure`: nothing may be sent now.
    public var ready: () throws -> Void
    /// May what is in this folder be sent? Asked for each one on the way. May throw like `ready`.
    public var enter: (URL) throws -> Bool
    /// The same for each file, once it is open. Throws a `FileFailure`: nothing may be sent any more.
    public var may: (Int32) throws -> Bool
    /// Told right before the offer: a status, what to say, and the id of the transfer. Or why there is no offer.
    public var tell: (UInt8, String, UInt32) -> Void
}

/// An open folder that a transfer goes into.
public struct FileTarget {
    /// A path that leads to it whatever happens to its name.
    public var dir: URL
    /// Where the person finds it.
    public var shown: URL
    /// It is open for as long as this lives.
    public var open: AnyObject?
    /// Asked before each file. Throws a `FileFailure`: nothing more may go into it.
    public var still: () throws -> Void
}

/// Dropped files that aren't on this Mac's disk (a mail, a picture in Photos, one on a web page) are written
/// by the program they come from into a folder of ours, and sent from there like any other files, because an
/// offer needs every size (PROTOCOL.md §6.2). Private, and deleted with everything in it once nobody needs
/// it any more.
public final class DropFolder: @unchecked Sendable {
    public let url: URL
    /// Locked for as long as the folder is in use, by a lock that ends with this process.
    private let lock: Int32

    static var base: URL { FileManager.default.temporaryDirectory.appendingPathComponent("glide-drops", isDirectory: true) }
    private static func lockPath(_ dir: URL) -> String { dir.path + ".lock" }

    public convenience init() throws { try self.init(in: Self.base) }

    init(in base: URL) throws {
        let onlyUs = [FileAttributeKey.posixPermissions: 0o700]
        try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true, attributes: onlyUs)
        url = base.appendingPathComponent(UUID().uuidString, isDirectory: true)
        guard Self.isOurs(base) else { throw FileFailure(FileStatus.io, "\(base.path) is not a folder") }
        // First, so that `clean` never sees a folder in use without it.
        lock = open(Self.lockPath(url), O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
        guard lock >= 0, flock(lock, LOCK_EX | LOCK_NB) == 0 else { throw FileFailure(FileStatus.io, "cannot create a temporary folder") }
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: false, attributes: onlyUs)
    }

    deinit {
        try? FileManager.default.removeItem(at: url)
        if lock >= 0 { close(lock); unlink(Self.lockPath(url)) }
    }

    /// A folder in it for each program object that writes: two mails may have the same name.
    public func part(_ n: Int) throws -> URL {
        let u = url.appendingPathComponent(String(n), isDirectory: true)
        try FileManager.default.createDirectory(at: u, withIntermediateDirectories: false)
        return u
    }

    /// Deletes what a Glide that ended badly left. Takes a while if that is a lot.
    public static func clean() { clean(base) }

    /// A real folder of this user: a link that somebody put there is never followed.
    private static func isOurs(_ base: URL) -> Bool {
        var st = stat()
        return lstat(base.path, &st) == 0 && st.st_mode & S_IFMT == S_IFDIR && st.st_uid == getuid()
    }

    /// Goes by the lock files. What has none, or another name, isn't ours.
    static func clean(_ base: URL) {
        guard isOurs(base) else { return }
        for name in (try? FileManager.default.contentsOfDirectory(atPath: base.path)) ?? [] where name.hasSuffix(".lock") {
            guard UUID(uuidString: String(name.dropLast(5))) != nil else { continue }
            let dir = base.appendingPathComponent(String(name.dropLast(5)))
            let fd = open(lockPath(dir), O_RDWR | O_CLOEXEC | O_NOFOLLOW)
            guard fd >= 0 else { continue }
            defer { close(fd) }
            guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { continue }
            try? FileManager.default.removeItem(at: dir)
            unlink(lockPath(dir))
        }
    }
}

/// Keeps count of files that programs promised, until all are there. How many a program will write is only
/// known once it was asked, and some answer before that.
public struct PromisedFiles {
    private var expected: [Int], came: [Int]
    public private(set) var urls: [URL] = []
    /// The first thing that went wrong.
    public private(set) var failure: String?

    public init(sources: Int) {
        expected = Array(repeating: .max, count: sources); came = Array(repeating: 0, count: sources)
    }

    /// Source `i` was asked, and writes this many. At least one, even if it doesn't say.
    public mutating func asked(_ i: Int, files: Int) { expected[i] = max(files, 1) }

    public mutating func arrived(_ i: Int, _ url: URL, error: String?) {
        came[i] += 1
        if let error { failure = failure ?? error } else if !urls.contains(url) { urls.append(url) }
    }

    /// Nothing more will come, or nothing more matters.
    public var complete: Bool { failure != nil || zip(came, expected).allSatisfy { $0 >= $1 } }
}

import Foundation

/// The folders that partial files are in, so that what a crash leaves is deleted at the next start, wherever it is
/// (`windows/src/files/staging.rs` does the same). While a transfer writes into a folder, a small list in Glide's own
/// folder says so. A process holds its list locked: one that isn't locked is of a process that crashed.
public final class Unfinished: @unchecked Sendable {
    public static let shared = Unfinished()

    struct List: Codable {
        /// The partial files of that process have it in their names.
        var tag: UInt32
        var folders: [String]
    }

    /// A folder that isn't there (a drive that is unplugged) is looked for again at each start for this long.
    static let forgetAfter: TimeInterval = 30 * 86400
    private static let guardName = "lock"

    /// Tells the partial files of this process from those of another one.
    let tag: UInt32
    private let lock = NSLock()
    /// nil: nothing is written down.
    private var lists: URL?
    /// How many transfers go into each.
    private var folders: [String: Int] = [:]
    /// This process's list, while there is one.
    private var list: (url: URL, fd: Int32)?

    init(tag: UInt32 = .random(in: .min ... .max)) { self.tag = tag }

    /// At the start, with Glide's own folder: from now on it is written down where partial files are, and what a crash
    /// left is deleted in the background (a drive can take a while to answer).
    public func start(own: URL) {
        let dir = own.appendingPathComponent("unfinished", isDirectory: true)
        lock.withLock { lists = dir }
        DispatchQueue.global(qos: .utility).async { Self.clear(dir) }
    }

    func begin(_ folder: String) {
        lock.withLock {
            folders[folder, default: 0] += 1
            if folders[folder] == 1 { write() }
        }
    }

    func end(_ folder: String) {
        lock.withLock {
            guard let n = folders[folder] else { return }
            folders[folder] = n > 1 ? n - 1 : nil
            if n == 1 { write() }
        }
    }

    private func write() {
        guard let lists else { return }
        if folders.isEmpty {
            guard let l = list else { return }
            list = nil
            Self.guarded(lists) { unlink(l.url.path) }
            close(l.fd)
            return
        }
        if list == nil {
            try? FileManager.default.createDirectory(at: lists, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            Self.guarded(lists) {
                let u = lists.appendingPathComponent("\(getpid())-\(String(tag, radix: 16)).json")
                let fd = open(u.path, O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0o600)
                guard fd >= 0 else { return }
                guard flock(fd, LOCK_EX | LOCK_NB) == 0 else { close(fd); return }
                list = (u, fd)
            }
        }
        guard let fd = list?.fd, let text = try? JSONEncoder().encode(List(tag: tag, folders: folders.keys.sorted())) else {
            NSLog("glide: can't write down where partial files are")
            return
        }
        let n = text.withUnsafeBytes { pwrite(fd, $0.baseAddress, $0.count, 0) }
        if n == text.count { ftruncate(fd, off_t(n)); fsync(fd) }
    }

    /// Lists start and end one at a time, so that nobody sees one that isn't locked yet.
    private static func guarded(_ lists: URL, _ work: () -> Void) {
        let fd = open(lists.appendingPathComponent(guardName).path, O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { return }
        defer { close(fd) }
        if flock(fd, LOCK_EX) == 0 { work() }
    }

    /// Deletes what crashed processes left in the folders of their lists, and the lists.
    static func clear(_ lists: URL, now: Date = Date()) {
        var old: [(path: String, fd: Int32)] = []
        guarded(lists) {
            for name in (try? FileManager.default.contentsOfDirectory(atPath: lists.path)) ?? [] where name.hasSuffix(".json") {
                let path = lists.appendingPathComponent(name).path
                let fd = open(path, O_RDWR | O_CLOEXEC | O_NOFOLLOW)
                guard fd >= 0 else { continue }
                if flock(fd, LOCK_EX | LOCK_NB) == 0 { old.append((path, fd)) } else { close(fd) }
            }
        }
        for (path, fd) in old {
            defer { close(fd) }
            let list = FileManager.default.contents(atPath: path).flatMap { try? JSONDecoder().decode(List.self, from: $0) }
            // Each is asked, whatever the one before it said.
            let gone = (list?.folders ?? []).filter { !clear(folder: $0, tag: list?.tag ?? 0) }
            let written = (try? FileManager.default.attributesOfItem(atPath: path))?[.modificationDate] as? Date
            if gone.isEmpty || written.map({ now.timeIntervalSince($0) > forgetAfter }) ?? true { unlink(path) }
        }
    }

    /// False: the folder isn't there now.
    private static func clear(folder: String, tag: UInt32) -> Bool {
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: folder, isDirectory: &isDir), isDir.boolValue else { return false }
        FileIncoming.sweep(in: URL(fileURLWithPath: folder)) { name, _ in FileIncoming.tag(ofTemp: name) == tag }
        return true
    }
}

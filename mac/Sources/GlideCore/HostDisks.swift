import Darwin
import Foundation

/// What `HostFolders` asks macOS about paths and disks. Nothing here reads a file's contents.
enum HostDisks {
    /// The file systems that are mounted now.
    struct Mounts {
        /// Where, and whether it isn't this Mac's own (on the network), or isn't files.
        var all: [(at: String, away: Bool, hidden: Bool)]

        static func now() -> Mounts {
            var n = getfsstat(nil, 0, MNT_NOWAIT)
            guard n > 0 else { return Mounts(all: []) }
            // One could come in between.
            var list: [statfs] = Array(repeating: statfs(), count: Int(n) + 8)
            n = getfsstat(&list, Int32(MemoryLayout<statfs>.stride * list.count), MNT_NOWAIT)
            return Mounts(all: list.prefix(Int(max(n, 0))).map { m in
                let kind = text(m.f_fstypename), local = m.f_flags & UInt32(MNT_LOCAL) != 0
                return (text(m.f_mntonname), !local || ["autofs", "devfs", "fdesc", "volfs"].contains(kind), m.f_flags & UInt32(MNT_DONTBROWSE) != 0)
            })
        }

        private static func text<T>(_ chars: T) -> String {
            withUnsafeBytes(of: chars) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        }

        func away(_ path: String) -> Bool {
            // Without a list, or outside of it, nothing says that it is here. The later one of two at the same place
            // is on top.
            var best: (length: Int, away: Bool) = (-1, true)
            for m in all where HostFolders.inside(path, m.at) {
                let length = HostFolders.parts(m.at).count
                if length >= best.length { best = (length, m.away) }
            }
            return best.away
        }
    }

    /// This Mac's disk, then sticks and other disks, by the names that Finder shows.
    static func disks() -> [(name: String, url: URL)] {
        let others = Mounts.now().all.filter { !$0.away && !$0.hidden && $0.at.hasPrefix("/Volumes/") }.map(\.at).sorted()
        return (["/"] + others).map { (FileManager.default.displayName(atPath: $0), URL(fileURLWithPath: $0, isDirectory: true)) }
    }

    /// The thing itself, never what a link leads to. Never waits for a pipe, and reads nothing: a file that is only in
    /// the cloud stays there. A folder is opened so that it can be read.
    static func open(_ path: String, folder: Bool) -> Int32 {
        Darwin.open(path, (folder ? O_RDONLY | O_DIRECTORY : O_EVTONLY) | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
    }

    /// Where the open thing is now, without links and with the letters as they are on the disk.
    static func real(_ fd: Int32) -> String? {
        var buf = [CChar](repeating: 0, count: Int(MAXPATHLEN))
        guard fcntl(fd, F_GETPATH, &buf) == 0 else { return nil }
        return String(cString: buf)
    }

    /// A path that leads to the open folder whatever happens to its name. A disk that has none (exFAT) gives its
    /// path, as long as that still leads there.
    static func through(_ fd: Int32, _ st: stat, _ real: String) -> String {
        let byNumber = "/.vol/\(UInt32(bitPattern: st.st_dev))/\(st.st_ino)"
        var there = stat()
        return lstat(byNumber, &there) == 0 && there.st_dev == st.st_dev && there.st_ino == st.st_ino ? byNumber : real
    }

    /// Finder's "hidden".
    static func hidden(_ name: String, _ st: stat) -> Bool { name.hasPrefix(".") || st.st_flags & UInt32(UF_HIDDEN) != 0 }

    /// Free space for something that a person wants to have there. macOS makes room for that. nil: it doesn't say.
    static func room(_ dir: URL) -> UInt64? {
        let v = try? dir.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey, .volumeAvailableCapacityKey])
        let most = max(v?.volumeAvailableCapacityForImportantUsage ?? 0, Int64(v?.volumeAvailableCapacity ?? 0))
        return most > 0 ? UInt64(most) : nil
    }
}

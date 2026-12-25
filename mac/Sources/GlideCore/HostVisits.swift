import Foundation

/// Who looks through this Mac's files, on one connection.
public struct FilesVisitor: Equatable, Sendable {
    /// The connection's number.
    public var id: Int
    public var key: Data
    /// The name saved when it was paired.
    public var name: String
    public init(id: Int, key: Data, name: String) { self.id = id; self.key = key; self.name = name }

    /// For the sign and the notification.
    public var looks: String { "\(name) is looking at files on this computer" }
    /// What the notification becomes when it is over.
    public var lookedAt: String { "\(name) looked at files on this computer" }
}

/// What the person at this Mac is told about others who look through its files (PROTOCOL.md §15.5). The same as
/// `person.rs`.
public final class HostVisits: @unchecked Sendable {
    public enum Notice: Equatable, Sendable {
        /// A new window. `alone`: without the screen, so the notification can end it.
        case looks(FilesVisitor, alone: Bool)
        /// The visit that `looks` told about is over.
        case over(FilesVisitor)
        /// How often a computer looked that isn't told about each time.
        case more(text: String)
        /// Files arrived, and where they are.
        case arrived(text: String, items: [URL])
    }

    /// Where the switch is.
    public static let theSwitch = "You can turn this off in Glide under Settings, Sharing."
    /// A viewer whose connection got lost is the same visit for this long.
    var sameVisit: TimeInterval = 5 * 60
    /// Transfers that follow each other so soon are told together, but nobody waits longer than `toldAfter` for that.
    var together: TimeInterval = 4, toldAfter: TimeInterval = 60
    /// Each computer is told about at most `often` times in `within`, visits and files each. Then once for all others.
    static let often = 3
    var within: TimeInterval = 5 * 60
    /// So many of the files are shown in Finder.
    static let itemsMax = 200

    private struct Arrived { var name: String, files: Int, dirs: [URL], items: [URL], first: TimeInterval, last: TimeInterval }

    private let lock = NSLock()
    /// When the connection of these viewers got lost.
    private var lost: [Data: TimeInterval] = [:]
    private var waiting: [Data: Arrived] = [:]
    /// When files and visits of these viewers were told, and how many visits weren't.
    private var toldFiles: [Data: [TimeInterval]] = [:], toldLooks: [Data: [TimeInterval]] = [:], more: [Data: Int] = [:]
    /// The connections whose `looks` was told, until they are over.
    private var shown: Set<Int> = []
    private let tell: @Sendable (Notice) -> Void

    /// `tell` runs on any queue.
    public init(tell: @escaping @Sendable (Notice) -> Void) { self.tell = tell }

    private static func now() -> TimeInterval { ProcessInfo.processInfo.systemUptime }

    /// A connection only for files is open. Not told when the viewer is back from a lost connection.
    public func opened(_ who: FilesVisitor) {
        let back = lock.withLock { () -> Bool in
            let now = Self.now()
            lost = lost.filter { now - $0.value < sameVisit }
            return lost.removeValue(forKey: who.key) != nil
        }
        if !back, mayTell(who) {
            lock.withLock { _ = shown.insert(who.id) }
            tell(.looks(who, alone: true))
        }
    }

    /// What of `times` counts for the limit now.
    private func recent(_ times: [TimeInterval]?) -> [TimeInterval] {
        let now = Self.now()
        return (times ?? []).filter { now - $0 < within }
    }

    /// Whether this visit is told about. If not, it is counted, and told with the others.
    private func mayTell(_ who: FilesVisitor) -> Bool {
        let wait = lock.withLock { () -> TimeInterval? in
            let told = recent(toldLooks[who.key]), n = more[who.key] ?? 0
            if n == 0, told.count < Self.often { toldLooks[who.key] = told + [Self.now()]; return nil }
            more[who.key] = n + 1
            return n == 0 ? told[0] + within - Self.now() : .infinity
        }
        guard let wait else { return true }
        if wait.isFinite {
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + max(0, wait)) { [self] in
                let n = lock.withLock { () -> Int in
                    toldLooks[who.key] = recent(toldLooks[who.key]) + [Self.now()]
                    return more.removeValue(forKey: who.key) ?? 0
                }
                tell(.more(text: "\(who.lookedAt) \(n) more \(n == 1 ? "time" : "times")"))
            }
        }
        return false
    }

    /// It is over. `lost`: nobody closed it.
    public func closed(_ who: FilesVisitor, lost isLost: Bool) {
        let told = lock.withLock { () -> Bool in
            if isLost { lost[who.key] = Self.now() }
            return shown.remove(who.id) != nil
        }
        if told { tell(.over(who)) }
    }

    /// The viewer looks through the folders here beside the screen, for the first time in its session.
    public func looked(_ who: FilesVisitor) { if mayTell(who) { tell(.looks(who, alone: false)) } }

    /// Files arrived and stay, whether or not their transfer was finished.
    public func gotFiles(_ who: FilesVisitor, files: Int, dir: URL, items: [URL]) {
        let isFirst = lock.withLock { () -> Bool in
            let now = Self.now()
            var a = waiting[who.key] ?? Arrived(name: who.name, files: 0, dirs: [], items: [], first: now, last: now)
            defer { waiting[who.key] = a }
            a.files += files; a.last = now
            if !a.dirs.contains(where: { $0.path == dir.path }) { a.dirs.append(dir) }
            for i in items where a.items.count < Self.itemsMax && !a.items.contains(i) { a.items.append(i) }
            return waiting[who.key] == nil
        }
        if isFirst { look(who.key, after: together / 4) }
    }

    /// Tells it once no more came for a while.
    private func look(_ key: Data, after: TimeInterval) {
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + after) { [self] in
            let (over, again) = lock.withLock { () -> (Arrived?, TimeInterval?) in
                guard let a = waiting[key] else { return (nil, nil) }
                let now = Self.now(), told = recent(toldFiles[key])
                if now - a.last < together, now - a.first < toldAfter { return (nil, together / 4) }
                if told.count >= Self.often { return (nil, max(together / 4, told[0] + within - now)) }
                toldFiles[key] = told + [now]
                waiting[key] = nil
                return (a, nil)
            }
            if let a = over { tell(.arrived(text: Self.put(a.name, a.files, a.dirs), items: a.items)) }
            if let again { look(key, after: again) }
        }
    }

    /// "Mac put 3 files into Documents"
    static func put(_ name: String, _ files: Int, _ dirs: [URL]) -> String {
        let into: String
        if dirs.count == 1 {
            let d = dirs[0], n = LogText.oneLine(d.lastPathComponent, max: 100), up = LogText.oneLine(d.deletingLastPathComponent().lastPathComponent, max: 100)
            // Where received files go is often a folder of Glide's in Downloads.
            into = n == "Glide" && !up.isEmpty && up != "/" ? "\(up)/\(n)" : n
        } else { into = "\(dirs.count) folders" }
        return "\(name) put \(FileOffers.fileText(files)) into \(into)"
    }
}

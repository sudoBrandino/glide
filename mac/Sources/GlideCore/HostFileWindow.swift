import Foundation

/// The host's end of the file window (PROTOCOL.md §15): answers what the viewer asks about this Mac's folders, and
/// starts what it gets and puts. `HostFolders` knows what may be seen, and `FileTransferEngine` moves the files.
public final class HostFileWindow: @unchecked Sendable {
    /// What the viewer may do besides looking.
    public struct Ways: Equatable, Sendable {
        public var get: Bool, put: Bool
        public init(get: Bool, put: Bool) { self.get = get; self.put = put }
    }

    /// What the rest of the host knows. Called on any queue.
    public struct Host {
        /// Paired computers may look through the folders here, as the switch is now.
        public var allowed: () -> Bool
        /// Nobody may see or take anything now. A Mac that can't tell counts as locked.
        public var locked: () -> Bool
        /// The viewer looks through the folders here, for the first time in its session.
        public var looked: () -> Void
        public var log: (String) -> Void
        public init(allowed: @escaping () -> Bool, locked: @escaping () -> Bool, looked: @escaping () -> Void = {}, log: @escaping (String) -> Void = { _ in }) {
            self.allowed = allowed; self.locked = locked; self.looked = looked; self.log = log
        }
    }

    /// The switch is off.
    public static let off = "looking through files is turned off on that computer"
    public static let locked = "The other computer is locked"
    private static let noPut = "receiving files is turned off on that computer"

    /// Questions that wait for their turn. A person asks one at a time.
    static let waitingMax = 32
    /// A part of a listing that isn't on its way after this long: the viewer reads nothing.
    static let partWait: TimeInterval = 60

    private let folders: HostFolders, ways: Ways, engine: FileTransferEngine, host: Host
    /// `sent` runs once the message left this Mac's queue. Parts of a listing wait for it, so that the picture and
    /// everything else come between them.
    private let tell: (FolderMessage, _ sent: (() -> Void)?) -> Void
    /// Its own: macOS may ask the person here whether Glide may see a folder, and the one who looks waits for that.
    private let queue = DispatchQueue(label: "glide.file-window", qos: .userInitiated)
    private let lock = NSLock()
    /// Counts the `open`s: a new one ends the one that still runs.
    private var opens = 0, waiting = 0, stopped = false
    /// `queue` only.
    private var looked = false
    private var todo: [(m: FolderMessage, open: Int)] = []

    public init(_ places: HostFolders.Places, ways: Ways, engine: FileTransferEngine, host: Host, tell: @escaping (FolderMessage, (() -> Void)?) -> Void) {
        folders = HostFolders(places)
        self.ways = ways; self.engine = engine; self.host = host; self.tell = tell
    }

    public func stop() {
        lock.withLock { stopped = true }
        engine.kept.asks.forget(self)
    }

    private func isCurrent(_ open: Int) -> Bool { lock.withLock { opens == open && !stopped } }

    /// A message from the viewer, in their order. Returns quickly.
    public func handle(_ m: FolderMessage) {
        switch m {
        case .open, .get, .new: break
        // Its offer comes right after it, and waits for the answer.
        case let .put(request, folder, transfer): return put(request, folder, transfer)
        // Only a host sends these.
        case .listing, .result: return
        }
        let (full, open) = lock.withLock { () -> (Bool, Int) in
            if case .open = m { opens += 1 }
            guard waiting < Self.waitingMax else { return (true, 0) }
            waiting += 1
            return (false, opens)
        }
        if full { return refuse(m, FileStatus.busy, "") }
        queue.async { [weak self] in
            self?.todo.append((m, open))
            self?.goOn()
        }
    }

    /// Answers what waits. An earlier connection of the same viewer can still wait for the person here (`FileWaits`):
    /// then it goes on after that.
    private func goOn() {
        while let next = todo.first {
            let again = { [weak self] () -> Void in self?.queue.async { self?.goOn() } }
            guard let returned = engine.kept.asks.enter(.look, engine.who, by: self, again: again) else { return }
            todo.removeFirst()
            lock.withLock { waiting -= 1 }
            answer(next.m, next.open)
            returned()
        }
    }

    private func result(_ request: UInt32, _ status: UInt8, _ detail: String = "", id: UInt32 = 0) {
        tell(.result(request: request, status: status, detail: detail, id: id), nil)
    }

    private func refuse(_ m: FolderMessage, _ status: UInt8, _ why: String) {
        switch m {
        case let .open(request, _, _): tell(.listing(request: request, status: status, detail: why, more: false, entries: []), nil)
        case let .get(request, _), let .new(request, _, _): result(request, status, why)
        default: break
        }
    }

    /// Throws why nothing may be seen or taken now: the switch, or the lock. Asked again wherever something takes a while.
    private static func check(_ h: Host) throws {
        guard h.allowed() else { throw FileFailure(FileStatus.declined, off) }
        guard !h.locked() else { throw FileFailure(FileStatus.later, locked) }
    }

    private func answer(_ m: FolderMessage, _ open: Int) {
        guard !lock.withLock({ stopped }) else { return }
        do { try Self.check(host) } catch { return refuse(m, Self.status(error), "\(error)") }
        if !looked {
            looked = true
            host.log("the viewer looks through this computer's folders")
            host.looked()
        }
        switch m {
        case let .open(request, folder, flags): list(request, folder, flags, open)
        case let .get(request, ids): get(request, ids)
        case let .new(request, folder, name):
            guard ways.put else { return result(request, FileStatus.declined, Self.noPut) }
            do {
                let id = try folders.newFolder(in: folder, name)
                // (Glide Cloud's audit log knows files only.)
                host.log("the viewer made a folder")
                result(request, FileStatus.ok, id: id)
            } catch { result(request, Self.status(error)) }
        default: break
        }
    }

    private static func status(_ e: Error) -> UInt8 { (e as? HostFolders.Refused)?.status ?? (e as? FileFailure)?.status ?? FileStatus.io }

    private func list(_ request: UInt32, _ folder: UInt32, _ flags: UInt8, _ open: Int) {
        guard isCurrent(open) else { return }
        var over: FileFailure?
        let now = { [host] () -> FileFailure? in do { try Self.check(host); return nil } catch { return error as? FileFailure } }
        let last = folders.list(folder, flags: flags) { entries in
            // A large folder takes a while.
            over = now()
            guard over == nil, isCurrent(open) else { return false }
            let gone = DispatchSemaphore(value: 0)
            tell(.listing(request: request, status: FileStatus.ok, detail: "", more: true, entries: entries)) { gone.signal() }
            let until = DispatchTime.now() + Self.partWait
            while gone.wait(timeout: .now() + 0.2) == .timedOut { if !isCurrent(open) || .now() >= until { return false } }
            return true
        }
        let end = { [tell] (status: UInt8, why: String, entries: [FolderEntry]) in tell(.listing(request: request, status: status, detail: why, more: false, entries: entries), nil) }
        // Nothing for one that a new question ended. Asked again at the end, as nothing may be shown after the lock.
        if let (status, entries) = last {
            guard isCurrent(open) else { return }
            if let f = now() { end(f.status, f.detail, []) } else { end(status, "", entries) }
        } else if let f = over {
            end(f.status, f.detail, [])
        }
    }

    private func get(_ request: UInt32, _ ids: [UInt32]) {
        guard ways.get else { return result(request, FileStatus.declined, "that computer doesn't send files") }
        guard !ids.isEmpty else { return result(request, FileStatus.nothing) }
        let items: [FilePick.Item]
        do { items = try folders.picked(ids) } catch { return result(request, Self.status(error)) }
        host.log("the viewer picked \(items.count) item(s)")
        // The switch counts for each file: one that is on its way may finish.
        let here = folders.maySend(), enter = folders.mayEnter(), host = host
        let may = { (fd: Int32) throws -> Bool in
            guard host.allowed() else { throw FileFailure(FileStatus.declined, Self.off) }
            return here(fd)
        }
        let pick = FilePick(items: items, ready: { try Self.check(host) }, enter: { try Self.check(host); return enter($0) }, may: may) { [tell] status, why, id in
            tell(.result(request: request, status: status, detail: why, id: id), nil)
        }
        engine.sendPicked(pick) { host.locked() ? Self.locked : nil }
    }

    private func put(_ request: UInt32, _ folder: UInt32, _ transfer: UInt32) {
        engine.put(transfer) { [folders, host, ways, tell] in
            func no(_ status: UInt8, _ why: String) -> FileFailure {
                tell(.result(request: request, status: status, detail: why, id: 0), nil)
                return FileFailure(status, why)
            }
            guard ways.put else { throw no(FileStatus.declined, Self.noPut) }
            do { try Self.check(host) } catch { throw no(Self.status(error), "\(error)") }
            let o: HostFolders.Opened
            do { o = try folders.folder(folder) } catch { let s = Self.status(error); throw no(s, FileStatus.text(s)) }
            tell(.result(request: request, status: FileStatus.ok, detail: "", id: 0), nil)
            return FileTarget(dir: URL(fileURLWithPath: o.path, isDirectory: true), shown: URL(fileURLWithPath: o.real, isDirectory: true), open: o) {
                guard host.allowed() else { throw FileFailure(FileStatus.declined, Self.off) }
            }
        }
    }
}

import Foundation

// One update from the question to the restart (docs/design/UPDATES.md), without anything of the
// system: `UpdateSystem` does that. The Windows app has the same in windows/src/update.

/// What Glide remembers about updates, in `updates.json` next to host.json: the user's two answers,
/// the newest list it has seen, and how the last update went.
public struct UpdateMemory: Codable, Equatable, Sendable {
    /// How the last update went, until somebody closes the message.
    public struct News: Codable, Equatable, Sendable {
        public var version: String
        /// The computer that asked for it. nil: somebody here.
        public var by: String?
        /// That computer's key: a name isn't proof of who it is.
        public var byKey: String?
        /// Seconds since 1970.
        public var at: UInt64
        /// Why the new version isn't kept. nil: it worked.
        public var why: String?
        /// Then: where the old one is. nil: it is back.
        public var old: OldGlide?
        public init(version: String, by: String?, byKey: String? = nil, at: UInt64, why: String?, old: OldGlide? = nil) {
            self.version = version; self.by = by; self.byKey = byKey; self.at = at; self.why = why; self.old = old
        }
    }

    /// The highest number and version that one key has signed correctly.
    public struct Seen: Codable, Equatable, Sendable {
        public var number: UInt64 = 0
        public var version = ""
        public init(number: UInt64 = 0, version: String = "") { self.number = number; self.version = version }
    }

    /// A version that didn't run here, and when (seconds since 1970).
    public struct Failed: Codable, Equatable, Sendable {
        public var version: String, at: UInt64
        public init(version: String, at: UInt64) { self.version = version; self.at = at }
    }

    /// "Look for new versions once a day". nil: not asked yet, so nothing is sent.
    public var look: Bool?
    /// "Let paired computers update Glide here". nil: yes.
    public var fromViewers: Bool?
    /// What was correctly signed, by key.
    public var seen: [String: Seen] = [:]
    /// Keys that a list from a later key took out of use. They are kept in a second place too (`UpdateStore`).
    public var withdrawn: [String] = []
    /// When GitHub last gave a usable answer, in seconds since 1970.
    public var looked: UInt64 = 0
    /// The newest list, as it was signed: checked again whenever it is used.
    public var list = Data()
    /// Not offered again by itself for some days.
    public var failed: Failed?
    public var news: News?
    /// The newest version a notification was shown for.
    public var told: String?

    public init() {}

    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        look = try c.decodeIfPresent(Bool.self, forKey: .look)
        fromViewers = try c.decodeIfPresent(Bool.self, forKey: .fromViewers)
        seen = try c.decodeIfPresent([String: Seen].self, forKey: .seen) ?? [:]
        withdrawn = try c.decodeIfPresent([String].self, forKey: .withdrawn) ?? []
        looked = try c.decodeIfPresent(UInt64.self, forKey: .looked) ?? 0
        list = try c.decodeIfPresent(Data.self, forKey: .list) ?? Data()
        failed = try c.decodeIfPresent(Failed.self, forKey: .failed)
        news = try c.decodeIfPresent(News.self, forKey: .news)
        told = try c.decodeIfPresent(String.self, forKey: .told)
    }

    public static let fileName = "updates.json"

    /// A missing file: nothing remembered. A broken one, too, but then somebody may have said that other
    /// computers can't update Glide here, so they can't until it is said again. An error: there is one, but
    /// it can't be opened right now, so nothing may be saved in its place.
    public static func read(_ url: URL) throws -> UpdateMemory {
        var st = stat()
        if lstat(url.path, &st) != 0, errno == ENOENT { return UpdateMemory() }
        let d = try Data(contentsOf: url)
        return (try? JSONDecoder().decode(UpdateMemory.self, from: d)) ?? careful
    }

    /// Nothing is known, so other computers can't update Glide.
    static let careful: UpdateMemory = {
        var m = UpdateMemory()
        m.fromViewers = false
        return m
    }()

    /// On the disk when this returns, whole or as it was before.
    public func save(_ url: URL) throws {
        let new = url.appendingPathExtension("new")
        unlink(new.path)
        guard FileManager.default.createFile(atPath: new.path, contents: nil, attributes: [.posixPermissions: 0o600]) else { throw CocoaError(.fileWriteUnknown) }
        let h = try FileHandle(forWritingTo: new)
        try h.write(contentsOf: JSONEncoder().encode(self))
        try h.synchronize()
        try h.close()
        guard rename(new.path, url.path) == 0 else { throw CocoaError(.fileWriteUnknown) }
    }

    public var allowsViewers: Bool { fromViewers != false }

    /// The newest version that was correctly signed. Empty: none is known.
    public var newest: String { seen.values.map(\.version).reduce("") { $0.isEmpty || ReleaseVersion.older($0, $1) ? $1 : $0 } }

    /// Time for the daily look. A clock that was set back counts too.
    public func isDue(now: UInt64) -> Bool { look == true && (now < looked || now - looked >= 86400) }

    /// Reads a list that just arrived and remembers it. nil: it has nothing newer than `running`. Also
    /// when it is refused, it may have taken a key out of use (tools/glide_update.py, `Memory`).
    public mutating func take(_ data: Data, keys: UpdateKeys, running: String, now: UInt64) throws -> UpdateList? {
        let l = try UpdateList.open(data, keys: keys.without(withdrawn))
        try l.inTime(now: now)
        for k in keys.before(l.key) {
            seen[k] = nil
            if !withdrawn.contains(k) { withdrawn.append(k) }
        }
        var s = seen[l.key] ?? Seen()
        let isNewer = try l.isNewer(than: running, seenNumber: s.number, seenVersion: s.version, now: now)
        s.number = max(s.number, l.number)
        if s.version.isEmpty || ReleaseVersion.older(s.version, l.version) { s.version = l.version }
        seen[l.key] = s
        looked = now
        list = data
        return isNewer ? l : nil
    }

    /// The remembered list, if it has something newer than `running`.
    mutating func newer(keys: UpdateKeys, running: String, now: UInt64) -> UpdateList? {
        do {
            let l = try UpdateList.open(list, keys: keys.without(withdrawn)), s = seen[l.key] ?? Seen()
            return try l.isNewer(than: running, seenNumber: s.number, seenVersion: s.version, now: now) ? l : nil
        } catch {
            // Such as the one of a Glide that knew no pairs: the last look doesn't count either. Whether Glide
            // may look stays as the user said.
            looked = 0
            return nil
        }
    }

    /// The last check of a prepared update, right before the exchange and without a network. `self`: what is
    /// saved now, because a newer list may have been seen or the key withdrawn since it was prepared.
    /// `version`: the one that was prepared.
    public func check(prepared text: Data, version: String, keys: UpdateKeys, running: String, appleSilicon: Bool = Updater.isAppleSilicon, now: UInt64) throws -> UpdateList {
        do {
            let l = try UpdateList.open(text, keys: keys.without(withdrawn)), s = seen[l.key] ?? Seen()
            guard l.version == version else { throw UpdateFolder.Problem("the list is for Glide \(l.version), not for \(version)") }
            guard try l.isNewer(than: running, seenNumber: s.number, seenVersion: s.version, now: now) else { throw UpdateFolder.Problem("Glide \(version) isn’t newer") }
            guard l.forMac(appleSilicon: appleSilicon) != nil else { throw UpdateFolder.Problem("Glide \(version) has no download for this Mac") }
            return l
        } catch let e as UpdateList.Refused { throw UpdateFolder.Problem("the list can’t be used: \(e)") }
    }

    /// A clock that was set back doesn't make it wait for years.
    private func failed(_ version: String, within time: UInt64, now: UInt64) -> Bool {
        failed.map { $0.version == version && max(now, $0.at) - min(now, $0.at) < time } ?? false
    }
    /// Glide says by itself that this version is there: one that didn't run, after some days. The reason
    /// may be gone.
    public func offers(_ version: String, now: UInt64) -> Bool { !failed(version, within: 3 * 86400, now: now) }
    /// Another computer may start the update to this version.
    public func viewerMay(_ version: String, now: UInt64) -> Bool { !failed(version, within: 86400, now: now) }
}

/// The second place for `UpdateMemory.withdrawn`. A settings file that is gone, broken or out of a backup
/// brings no key back: one is out of use if either place says so.
public protocol UpdateSecond: Sendable {
    /// Empty: nothing was kept there. An error: it can't be read right now.
    func read() throws -> [String]
    /// Adds to what is there.
    func add(_ keys: [String]) throws
}

/// The settings file and the second place, for those who decide which keys count.
public struct UpdateStore: Sendable {
    private let file: URL, second: any UpdateSecond
    public init(file: URL, second: any UpdateSecond) { self.file = file; self.second = second }

    /// As `UpdateMemory.read`, with the withdrawn keys of both places. An error of either: nobody knows
    /// which keys count.
    public func read() throws -> UpdateMemory {
        var m = try UpdateMemory.read(file)
        for k in try second.read() {
            m.seen[k] = nil
            if !m.withdrawn.contains(k) { m.withdrawn.append(k) }
        }
        return m
    }

    /// In both places when this returns. If one fails, the other still has it.
    public func save(_ m: UpdateMemory) throws {
        let kept = Result { if !m.withdrawn.isEmpty { try second.add(m.withdrawn) } }
        try m.save(file)
        try kept.get()
    }

    /// `m` was just read: a place that has lost a withdrawn key gets it again.
    func mend(_ m: UpdateMemory) {
        func lacks(_ had: [String]?) -> Bool { had.map { had in m.withdrawn.contains { !had.contains($0) } } ?? false }
        if lacks(try? second.read()) || lacks((try? UpdateMemory.read(file))?.withdrawn) { try? save(m) }
    }
}

/// The old version, after the new one didn't run well.
public enum OldGlide: String, Codable, Sendable {
    /// It couldn't be put back yet. It stays in its folder, and Glide tries again when it starts.
    case later
    /// It is damaged or gone.
    case gone
}

public struct UpdateFailure: LocalizedError, Equatable {
    public var errorDescription: String? { why }
    /// What the other computer is told.
    public var step: UpdateStep
    /// For the log and, in Settings, for the user.
    public var why: String
    public init(_ step: UpdateStep, _ why: String) { self.step = step; self.why = why }
}

/// Who wants the update.
public enum UpdateAsked: Equatable, Sendable {
    /// Somebody here. It waits until nobody uses Glide.
    case here
    /// The same, but open windows to other computers are closed ("Close them now").
    case hereNow
    /// The computer that controls this one: its name and its key.
    case viewer(String, key: String)

    public var viewer: String? { if case let .viewer(v, _) = self { return v } else { return nil } }
    public var viewerKey: String? { if case let .viewer(_, k) = self { return k } else { return nil } }
}

/// The session that controls this computer. Its key says who it is: two computers may have the same name.
public struct UpdateViewer: Equatable, Sendable {
    public var session: Int, key: String
    public init(session: Int, key: String) { self.session = session; self.key = key }

    /// `running` must not end for an update that `asker` wants: it is somebody else's session. `known`: the
    /// last one that said hello.
    public static func isAnother(_ running: Int?, asker: String, known: UpdateViewer?) -> Bool {
        running.map { $0 != known?.session || known?.key != asker } ?? false
    }

    /// It asked for the update that went back a moment ago.
    public func hears(_ n: UpdateMemory.News, now: UInt64) -> Bool {
        n.why != nil && n.byKey == key && max(now, n.at) - min(now, n.at) < 600
    }
}

/// What it is doing, or how the last try ended.
public struct UpdateDoing: Equatable, Sendable {
    /// nil: nothing, and nothing to tell.
    public var step: UpdateStep?
    public var percent: UInt8 = 0
    public var version = ""
    /// It is ready and waits until nobody uses Glide.
    public var waiting = false
    /// More about a failure.
    public var why = ""
    /// Retrying a failed check must never install a version, even if one is cached.
    public var checkOnly = false
    public init(_ step: UpdateStep? = nil, percent: UInt8 = 0, version: String = "", waiting: Bool = false, why: String = "") {
        self.step = step; self.percent = percent; self.version = version; self.waiting = waiting; self.why = why
    }
    public var isBusy: Bool { step?.isBusy ?? false }
}

public protocol UpdateSystem: AnyObject {
    /// None or one of the two: this Glide doesn't update itself, and nothing below happens.
    var keys: UpdateKeys { get }
    var now: UInt64 { get }
    /// The whole answer, at most `max` bytes. `progress` gets the bytes so far; false stops.
    func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data
    /// Somebody uses Glide here, so it can't restart now.
    func inUse(_ asked: UpdateAsked) -> Bool
    /// Puts the new app next to the installed one, checked. `text`: the signed list; `zip` is what it names.
    func prepare(_ text: Data, _ list: UpdateList, zip: Data, asked: UpdateAsked) throws
    /// Starts the helper and ends Glide. False: somebody uses Glide after all, and it goes on running.
    func restart(_ asked: UpdateAsked) throws -> Bool
    /// What was prepared isn't installed after all.
    func forget()
    /// `Updater.doing` changed.
    func changed()
    func log(_ line: String)
}

public final class Updater: @unchecked Sendable {
    /// GitHub answers with the newest release that is published and isn't a candidate.
    public static func latest(_ keys: UpdateKeys) -> String { "\(releases)/latest/download/\(keys.listName)" }
    static let releases = "https://github.com/sudoBrandino/glide/releases"
    #if arch(arm64)
    public static let isAppleSilicon = true
    #else
    public static let isAppleSilicon = false
    #endif
    /// A viewer's next request gets the same answer for this long, whatever it was: asking often costs
    /// this computer nothing.
    static let again: TimeInterval = 60
    /// Somebody here has cancelled an update: other computers can't start one again before this.
    static let cancelledFor: UInt64 = 3600

    private static let unread = UpdateFailure(.noRoom, "the settings can’t be read right now")

    private let lock = NSLock()
    private var _memory: UpdateMemory
    /// The settings are there, but couldn't be opened yet. Nothing is saved until they are read.
    private var isUnread = false
    /// How an update ended, which couldn't be saved for that reason.
    private var late: UpdateMemory.News?
    private var _newer: UpdateList?
    private var _doing = UpdateDoing()
    /// How the last look or update ended.
    private var end: (at: Date, doing: UpdateDoing)?
    /// When somebody here cancelled, in seconds since 1970.
    private var refused: UInt64?
    private var logged: (at: Date, line: String)?
    private var cancelled = false
    /// "Close them now" was chosen while it waited.
    private var isNow = false

    private let store: UpdateStore?
    private let running: String
    private let keys: UpdateKeys
    /// How long nobody must have used Glide before an update that had to wait begins: a short loss of
    /// the network isn't the end of a session.
    private let quiet: TimeInterval
    private var time: UInt64 { UInt64(Date().timeIntervalSince1970) }

    public init(store: UpdateStore?, running: String, keys: UpdateKeys, now: UInt64, quiet: TimeInterval = 10) {
        self.store = store; self.running = running; self.keys = keys; self.quiet = quiet
        do {
            _memory = try store?.read() ?? UpdateMemory()
            store?.mend(_memory)
        } catch { (_memory, isUnread) = (.careful, true) }
        _newer = _memory.newer(keys: keys, running: running, now: now)
    }

    /// Tries again to read the settings, if they couldn't be opened before. With the lock.
    private func readAgain() {
        guard isUnread, let store, let m = try? store.read() else { return }
        store.mend(m)
        (_memory, isUnread) = (m, false)
        if let n = late {
            late = nil
            note(n)
            try? store.save(_memory)
        }
        _newer = _memory.newer(keys: keys, running: running, now: time)
    }

    private func note(_ n: UpdateMemory.News) {
        _memory.failed = n.why == nil ? nil : .init(version: n.version, at: n.at)
        _memory.news = n
    }

    public var doing: UpdateDoing { lock.withLock { _doing } }
    public var memory: UpdateMemory { lock.withLock { readAgain(); return _memory } }

    /// The newer version, if one is known. `offer`: not one that already failed here.
    public func newer(offer: Bool) -> UpdateList? {
        let t = time
        return lock.withLock {
            readAgain()
            return _newer.flatMap { offer && !_memory.offers($0.version, now: t) ? nil : $0 }
        }
    }

    public func remember(_ change: (inout UpdateMemory) -> Void) throws {
        try lock.withLock {
            readAgain()
            guard !isUnread else { throw Self.unread }
            change(&_memory)
            try store?.save(_memory)
        }
    }

    /// The last update is over: what is said about it until somebody closes it.
    public func ended(_ news: UpdateMemory.News) throws {
        try lock.withLock {
            readAgain()
            note(news)
            if isUnread { late = news; throw Self.unread }
            try store?.save(_memory)
        }
    }

    /// The same line again and again says nothing new, unless somebody here has asked again.
    public func log(_ s: UpdateSystem, _ line: String) {
        let isNew = lock.withLock { () -> Bool in
            if let l = logged, l.line == line, -l.at.timeIntervalSinceNow < Self.again { return false }
            logged = (Date(), line)
            return true
        }
        if isNew { s.log("update: \(line)") }
    }

    /// Closes the message about how it ended.
    public func dismiss() { lock.withLock { if !_doing.isBusy { _doing = UpdateDoing() } } }
    public func cancel() { lock.withLock { cancelled = true } }
    /// The restart didn't happen: Glide is still here.
    public func stillHere(_ s: UpdateSystem, why: String) {
        if doing.step == .restarting { set(s, UpdateDoing(.noRoom, why: why)) }
    }
    /// Doesn't wait any longer for windows to other computers.
    public func now() { lock.withLock { isNow = true } }

    private var isCancelled: Bool { lock.withLock { cancelled } }

    private func set(_ s: UpdateSystem, _ d: UpdateDoing) {
        let same = lock.withLock { () -> Bool in
            if _doing == d { return true }
            if let step = d.step, step.failed || step == .current { end = (Date(), d) }
            _doing = d
            return false
        }
        if !same { s.changed() }
    }

    /// One at a time. False: something is going on already.
    private func begin(_ s: UpdateSystem) -> Bool {
        let began = lock.withLock { () -> Bool in
            if _doing.isBusy { return false }
            _doing = UpdateDoing(.looking)
            cancelled = false
            isNow = false
            return true
        }
        if began { s.changed() }
        return began
    }

    /// Gets the newest list. nil: nothing newer.
    private func ask(_ s: UpdateSystem) throws -> UpdateList? {
        guard s.keys.isComplete else { throw UpdateFailure(.unchecked, "this copy of Glide doesn’t update itself") }
        // Nobody knows which of the keys still count.
        guard lock.withLock({ readAgain(); return !isUnread }) else { throw Self.unread }
        let data: Data, now = s.now
        do { data = try s.get(Self.latest(s.keys), max: s.keys.maxBytes) { _ in true } } catch { throw UpdateFailure(.unchecked, Self.text(error)) }
        let before = memory
        var m = before
        let found = Result { try m.take(data, keys: s.keys, running: running, now: now) }
        if m != before {
            // Somebody may have answered the question meanwhile: only what the look learned. Without it an
            // older list could pass for the newest next time.
            do { try remember { ($0.seen, $0.withdrawn, $0.looked, $0.list) = (m.seen, m.withdrawn, m.looked, m.list) } } catch {
                throw UpdateFailure(.noRoom, "can’t save what was found: \(error.localizedDescription)")
            }
            // Also when it is refused: the key of the version that was known may have been withdrawn.
            lock.withLock { _newer = _memory.newer(keys: s.keys, running: running, now: now) }
        }
        do { return try found.get() } catch { throw UpdateFailure(.unchecked, "GitHub’s answer can’t be used: \(error)") }
    }

    private static func text(_ e: Error) -> String { (e as? UpdateFailure)?.why ?? e.localizedDescription }

    /// Asks GitHub. `quiet`: the daily look, which says nothing unless there is something new.
    public func look(_ s: UpdateSystem, quiet: Bool) {
        guard s.keys.isComplete, begin(s) else { return }
        lock.withLock { logged = nil }
        var end = UpdateDoing()
        do {
            if try ask(s) == nil, !quiet { end = UpdateDoing(.current, version: running) }
        } catch {
            let f = error as? UpdateFailure ?? UpdateFailure(.unchecked, Self.text(error))
            log(s, f.why)
            if !quiet {
                end = UpdateDoing(f.step, why: f.why)
                end.checkOnly = true
            }
        }
        set(s, end)
    }

    private static let used = UpdateDoing(.inUse, why: "Glide is being used here")

    /// The answer to a viewer that needs no work. False: `install` has to find it.
    public func answer(_ s: UpdateSystem, _ asked: UpdateAsked) -> Bool {
        let now = s.now
        let (busy, held) = lock.withLock { () -> (Bool, UpdateDoing?) in
            if let r = refused, max(r, now) - min(r, now) < Self.cancelledFor { return (_doing.isBusy, Self.used) }
            return (_doing.isBusy, end.flatMap { -$0.at.timeIntervalSinceNow < Self.again ? $0.doing : nil })
        }
        if busy { return true }
        let d: UpdateDoing
        if let held { d = held } else if !s.keys.isComplete { d = UpdateDoing(.refused) } else if s.inUse(asked) {
            d = Self.used
        } else { return false }
        // Told again, also when it is the same.
        let told = lock.withLock { () -> Bool in
            if _doing.isBusy { return false }
            _doing = d
            return true
        }
        if told { s.changed() }
        return true
    }

    /// All of it, up to the restart. Returns when it has ended, or when Glide is about to.
    public func install(_ s: UpdateSystem, _ asked: UpdateAsked) {
        if asked.viewer != nil, answer(s, asked) { return }
        guard s.keys.isComplete, begin(s) else { return }
        if asked.viewer == nil { lock.withLock { (logged, refused) = (nil, nil) } }
        do { try run(s, asked) } catch {
            if isCancelled {
                // The viewer hears why it doesn't go on; here nobody has to be told.
                if asked.viewer != nil { set(s, Self.used) }
                let now = s.now
                lock.withLock { (refused, end) = (now, nil) }
                return set(s, UpdateDoing())
            }
            let f = error as? UpdateFailure ?? UpdateFailure(.noRoom, Self.text(error))
            log(s, f.why)
            set(s, UpdateDoing(f.step, why: f.why))
        }
    }

    private func run(_ s: UpdateSystem, _ asked: UpdateAsked) throws {
        guard let list = try ask(s) else { return set(s, UpdateDoing(.current, percent: 100, version: running)) }
        let v = list.version
        // It would only go back again. Somebody here can still try.
        if asked.viewer != nil, !memory.viewerMay(v, now: time) { return set(s, UpdateDoing(.wentBack, version: v, why: "it didn’t run well here before")) }
        guard let file = list.forMac(appleSilicon: Self.isAppleSilicon) else { throw UpdateFailure(.unchecked, "\(v) has no download for this Mac") }
        s.log("update: Glide \(v), asked for by \(asked.viewer ?? "somebody here")")
        set(s, UpdateDoing(.downloading, version: v))
        var last = Date()
        let zip: Data
        do {
            zip = try s.get("\(Self.releases)/download/v\(v)/\(file.name)", max: file.size) { [self] n in
                if -last.timeIntervalSinceNow >= 0.5 {
                    last = Date()
                    set(s, UpdateDoing(.downloading, percent: UInt8(min(n, file.size) * 100 / file.size), version: v))
                }
                return !isCancelled
            }
        } catch { throw UpdateFailure(.badDownload, Self.text(error)) }
        guard file.matches(zip) else { throw UpdateFailure(.badDownload, "\(file.name) isn’t the file the Glide project published") }
        try s.prepare(memory.list, list, zip: zip, asked: asked)
        do { try finish(s, asked, v) } catch {
            s.forget()
            throw error
        }
    }

    /// Everything is prepared: the restart, as soon as nobody uses Glide.
    private func finish(_ s: UpdateSystem, _ who: UpdateAsked, _ v: String) throws {
        var asked = who
        let used = UpdateFailure(.inUse, Self.used.why)
        var wait = s.inUse(asked)
        while true {
            if wait {
                if asked.viewer != nil { throw used }
                set(s, UpdateDoing(.downloading, percent: 100, version: v, waiting: true))
                var since = Date()
                while -since.timeIntervalSinceNow < quiet {
                    if isCancelled { throw used }
                    if lock.withLock({ isNow }), !s.inUse(.hereNow) { asked = .hereNow; break }
                    Thread.sleep(forTimeInterval: min(0.2, quiet / 4))
                    if s.inUse(asked) { since = Date() }
                }
            }
            if isCancelled { throw used }
            set(s, UpdateDoing(.restarting, percent: 100, version: v))
            do { if try s.restart(asked) { return } } catch { throw UpdateFailure(.noRoom, "the update can’t start: \(Self.text(error))") }
            wait = true
        }
    }
}

// MARK: - The proof

/// How this Mac stands: before an update, and what the new version answers when it is asked. Read by
/// another version than the one that wrote it, so fields may be missing or new.
public struct UpdateStanding: Codable, Equatable, Sendable {
    public var version = ""
    /// "Allow this computer to be controlled".
    public var allow = false
    /// The port it listens on for viewers. 0: it doesn't, or not yet.
    public var port: UInt16 = 0
    /// The address, where it isn't every one.
    public var address: String?
    /// The host key's fingerprint.
    public var key = ""
    /// Paired computers.
    public var paired = 0
    /// Starts at login.
    public var login = false
    public var screenRecording = false
    public var accessibility = false
    /// True even if neither key works. Older health replies omit this field.
    package var checksSigningKeys = false
    /// Omitted in older jobs and when the role has no usable signing key.
    package var hostMLDSA65: String?
    package var viewerMLDSA65: String?

    public init() {}

    // An update can disable session proofs and still use the same signing keys.
    package mutating func checkSigners(host: URL, viewer: URL) {
        checksSigningKeys = true
        hostMLDSA65 = OwnSigningKey.signingDigest(beside: host, role: .host)
        viewerMLDSA65 = OwnSigningKey.signingDigest(beside: viewer, role: .viewer)
    }

    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        version = try c.decodeIfPresent(String.self, forKey: .version) ?? ""
        allow = try c.decodeIfPresent(Bool.self, forKey: .allow) ?? false
        port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? 0
        address = try c.decodeIfPresent(String.self, forKey: .address)
        key = try c.decodeIfPresent(String.self, forKey: .key) ?? ""
        paired = try c.decodeIfPresent(Int.self, forKey: .paired) ?? 0
        login = try c.decodeIfPresent(Bool.self, forKey: .login) ?? false
        screenRecording = try c.decodeIfPresent(Bool.self, forKey: .screenRecording) ?? false
        accessibility = try c.decodeIfPresent(Bool.self, forKey: .accessibility) ?? false
        checksSigningKeys = try c.decodeIfPresent(Bool.self, forKey: .checksSigningKeys) ?? false
        hostMLDSA65 = try c.decodeIfPresent(String.self, forKey: .hostMLDSA65)
        viewerMLDSA65 = try c.decodeIfPresent(String.self, forKey: .viewerMLDSA65)
    }

    /// The control socket's answer to `health`: "health {…}", or nil.
    public init?(reply: String) {
        guard reply.hasPrefix("health "), let s = try? JSONDecoder().decode(Self.self, from: Data(reply.dropFirst(7).utf8)) else { return nil }
        self = s
    }

    public var reply: String {
        let e = JSONEncoder()
        e.outputFormatting = .sortedKeys
        return "health " + String(decoding: (try? e.encode(self)) ?? Data("{}".utf8), as: UTF8.self)
    }

    /// What is wrong with the new version (`self`), or nil when all is as before. Asked again and again
    /// until the time is up: something may still be starting.
    public func wrong(before b: UpdateStanding, version v: String) -> String? {
        if version != v { return "Glide \(version) is running" }
        if allow != b.allow { return "“Allow this computer to be controlled” changed" }
        if b.login && !login { return "it no longer opens at login" }
        if paired < b.paired { return "paired computers are missing" }
        if b.screenRecording && !screenRecording { return "macOS took back the Screen Recording permission" }
        if b.accessibility && !accessibility { return "macOS took back the \(MacPermission.control.name) permission" }
        if checksSigningKeys, let old = b.hostMLDSA65, hostMLDSA65 != old { return "Glide can’t sign with the same host identity key" }
        if checksSigningKeys, let old = b.viewerMLDSA65, viewerMLDSA65 != old { return "Glide can’t sign with the same viewer identity key" }
        if b.port != 0 {
            if port == 0 { return "it doesn’t listen for other computers" }
            if !b.key.isEmpty && key != b.key { return "this computer’s key changed" }
        }
        return nil
    }
}

/// The note about an update under way, in the working folder.
public struct UpdateJob: Codable, Equatable, Sendable {
    public enum Phase: String, Codable, Sendable {
        /// Everything is prepared, nothing is exchanged.
        case ready
        /// The new app is about to be, or is, in its place. It still has to prove itself.
        case proving
        /// It didn't, and the old one has to come back.
        case back
        /// Over: the new version runs well, or (`why`) the old one is back.
        case done
        /// Over: somebody installed another version meanwhile. It is theirs, and nobody has to know.
        case dropped
    }
    public var phase = Phase.ready
    /// The version before, and the new one.
    public var from: String, to: String
    /// The installed app.
    public var app: String
    public var before: UpdateStanding
    /// The computer that asked for the update. nil: somebody here.
    public var by: String?
    public var byKey: String?
    /// Why the new version isn't kept.
    public var why: String?
    /// Then: where the old one is. nil: it is back.
    public var old: OldGlide?
    /// When that was found out, in seconds since 1970.
    public var tried: UInt64?
    /// The two apps, by which they are known again (`UpdateFolder.id`): the version alone doesn't tell
    /// one that somebody has installed since.
    public var oldID: UInt64?, newID: UInt64?

    public init(from: String, to: String, app: String, before: UpdateStanding, by: String?, byKey: String? = nil) {
        self.from = from; self.to = to; self.app = app; self.before = before; self.by = by; self.byKey = byKey
    }

    /// How it ended.
    public struct End: Equatable, Sendable {
        public var version: String, why: String?, old: OldGlide?, by: String?, byKey: String?
        public func news(at: UInt64) -> UpdateMemory.News { .init(version: version, by: by, byKey: byKey, at: at, why: why, old: old) }
    }

    /// The new app is in its place, and isn't there to stay yet.
    public var isOpen: Bool { phase == .proving || phase == .back }

    public func end(_ why: String?, _ old: OldGlide? = nil) -> End { End(version: to, why: why, old: old, by: by, byKey: byKey) }

    /// For the Glide that finds the note when no helper works on it any more. `running`: its own version.
    /// nil: nothing was exchanged, or somebody installed another one, and nobody has to know.
    public func outcome(running: String) -> End? {
        let half = why ?? "it couldn’t be finished"
        switch phase {
        case .done: return end(why, old)
        case .proving where running == to: return end(nil)
        case .back where running == to: return end(half, .gone)
        case .proving where running == from, .back where running == from: return end(half)
        case .proving, .back, .ready, .dropped: return nil
        }
    }
}

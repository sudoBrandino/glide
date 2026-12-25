import Foundation

/// Client audit events (docs/ENTERPRISE.md §9), batched to `POST /v1/audit`: at most 100 events
/// and 256 KiB per batch, sent a few seconds after the first queued event, or at once when a batch
/// is full. A batch that failed for a network error, `401`, `429` or `5xx` is retried later.
///
/// The other end of the session decides how many events there are and what the names look like, so
/// neither may cost other events (the same rules as `cloud/audit.rs` on Windows):
/// - an event always fits the cloud's limit on `detail`: long names are shortened, not refused;
/// - any other `4xx` refuses a batch for something in it. The event at fault is found by halving
///   the batch, and only that one is dropped, since it would be refused again (§6.7);
/// - with a full batch waiting, repeats are merged into one event (`events`, `last_ts`);
/// - at `maxQueued`, errors go first, then file events are folded together (their counts and sizes
///   stay right), then clipboard events go. What was dropped is counted and reported.
public final class AuditReporter: @unchecked Sendable {
    public static let maxBatch = 100
    public static let maxBatchBytes = 256 * 1024
    public static let maxQueued = 1000
    /// File names per event; the rest are counted in `names_omitted`.
    public static let maxNames = 50
    /// Encoded bytes of `names` per event, and of one name. The cloud takes 4096 bytes of `detail`
    /// and strings of up to 1024 UTF-16 units; the other keys need less than 300.
    static let namesBytes = 3600, nameBytes = 1000
    /// Encoded bytes of a `client.error`'s `code` and `message` (at most 500 characters).
    static let codeBytes = 200, messageBytes = 3000
    /// Room for the report of dropped events in its batch.
    static let reportBytes = 2048
    /// Seconds between two sends at least (the cloud allows 60 requests a minute per address),
    /// after a failed one, and after an event was refused.
    static let gap = 2.0, retryAfter = 30.0, refusedPause = 10.0

    /// An event that waits.
    private struct Waiting {
        let type: String
        let ts: String
        let sessionId: String?
        var detail: [String: JSONValue]
        /// `namesLength` of its names (`foldFiles` asks for it often).
        var namesLength: Int

        init(type: String, ts: String, sessionId: String?, detail: [String: JSONValue]) {
            self.type = type; self.ts = ts; self.sessionId = sessionId; self.detail = detail
            namesLength = 0
            namesLength = AuditReporter.namesLength(names.map { AuditReporter.jsonLength($0.stringValue ?? "") })
        }

        var event: AuditEvent { AuditEvent(type: type, ts: ts, sessionId: sessionId, detail: .object(detail)) }
        var isFile: Bool { type.hasPrefix("session.file_") }
        var isPartial: Bool { detail["partial"] == .bool(true) }
        var names: [JSONValue] { if case let .array(a)? = detail["names"] { return a }; return [] }
        /// How many events it stands for (repeats merged into it included).
        var times: Int64 { integer("events") ?? 1 }
        func integer(_ key: String) -> Int64? { if case let .integer(i)? = detail[key] { return i }; return nil }

        static let amounts: Set<String> = ["count", "bytes", "events", "last_ts"]
        /// The same thing again: only the amounts and times differ.
        func isRepeat(of o: Waiting) -> Bool {
            guard type == o.type, sessionId == o.sessionId else { return false }
            return detail.allSatisfy { Self.amounts.contains($0.key) || o.detail[$0.key] == $0.value }
                && o.detail.allSatisfy { Self.amounts.contains($0.key) || detail[$0.key] == $0.value }
        }

        /// Adds the amounts of the later event `o`.
        mutating func addUp(_ o: Waiting) {
            for k in ["count", "bytes"] {
                if let a = integer(k), let b = o.integer(k) { detail[k] = .integer(AuditReporter.sum(a, b)) }
            }
            detail["events"] = .integer(AuditReporter.sum(times, o.times))
            detail["last_ts"] = o.detail["last_ts"] ?? .string(o.ts)
        }

        /// The later file event `o` becomes part of this one: amounts added, names together as far
        /// as they fit.
        mutating func fold(_ o: Waiting) {
            var all = names
            var omitted = AuditReporter.sum(integer("names_omitted") ?? 0, o.integer("names_omitted") ?? 0)
            for n in o.names where !all.contains(n) {
                let length = AuditReporter.namesLength([AuditReporter.jsonLength(n.stringValue ?? "")])
                if all.count < AuditReporter.maxNames, namesLength + length <= AuditReporter.namesBytes {
                    all.append(n)
                    namesLength += length
                } else {
                    omitted += 1
                }
            }
            if !all.isEmpty { detail["names"] = .array(all) }
            if omitted > 0 { detail["names_omitted"] = .integer(omitted) }
            addUp(o)
        }
    }

    /// Events that were dropped and not yet reported.
    private struct Dropped {
        /// Event type → how many.
        var byType: [String: Int64] = [:]
        /// `ts` of the first one.
        var since: String?
        var total: Int64 { byType.values.reduce(0, AuditReporter.sum) }

        mutating func add(_ e: Waiting) {
            byType[e.type, default: 0] += e.times
            since = since ?? e.ts
        }

        mutating func merge(earlier d: Dropped) {
            byType.merge(d.byType, uniquingKeysWith: AuditReporter.sum)
            since = d.since ?? since
        }

        /// The report, as an event the cloud accepts: a `client.error` with the numbers.
        var event: Waiting {
            let types = byType.sorted { $0.key < $1.key }
            var d: [String: JSONValue] = [
                "code": .string("audit_dropped"),
                "message": .string("\(total) audit events were dropped: " + types.map { "\($0.value) \($0.key)" }.joined(separator: ", ")),
                "dropped": .integer(total),
            ]
            for (k, n) in types { d[k.replacingOccurrences(of: ".", with: "_")] = .integer(n) }
            if let since { d["since"] = .string(since) }
            return Waiting(type: "client.error", ts: CloudTime.format(Date()), sessionId: nil, detail: d)
        }
    }

    /// Events taken for one `POST`, with the report of what was dropped, if one is due.
    private struct Batch {
        var events: [Waiting] = []
        var dropped: Dropped?
        var body: AuditBatch { AuditBatch(events: events.map(\.event) + (dropped.map { [$0.event.event] } ?? [])) }
    }

    private let queue = DispatchQueue(label: "glide.cloud.audit")
    // On `queue`:
    private var events: [Waiting] = []
    private var dropped = Dropped()
    /// The cloud refused a batch, and the event it refused is among this many at the front.
    private var suspect = 0
    /// Events of the batch being sent (no longer in `events`).
    private var inFlight: Int?
    /// `flush` callers waiting for the batch in flight.
    private var waiters: [() -> Void] = []
    /// When the next flush is scheduled.
    private var flushAt: DispatchTime?
    private var lastSend: DispatchTime?
    /// After a failed send: no new attempt before this (new events don't cut the back-off short).
    private var retryAt: DispatchTime?
    /// The last attempt failed (the events are kept).
    private var failed = false
    private let delay: TimeInterval
    /// Set from other threads (the device's queue, the app): kept behind a lock.
    private let props = NSLock()
    private var _send: (AuditBatch) async throws -> Void
    private var _includeFileNames = true
    private var _log: (String) -> Void = { _ in }
    /// Sends one batch; throws to keep the events for a retry. Settable for tests.
    public var send: (AuditBatch) async throws -> Void {
        get { props.withLock { _send } }
        set { props.withLock { _send = newValue } }
    }
    /// File names in `session.file_*` (org setting `audit_file_names`).
    public var includeFileNames: Bool {
        get { props.withLock { _includeFileNames } }
        set { props.withLock { _includeFileNames = newValue } }
    }
    /// Local log (dropped events).
    public var log: (String) -> Void {
        get { props.withLock { _log } }
        set { props.withLock { _log = newValue } }
    }

    public init(delay: TimeInterval = 5, send: @escaping (AuditBatch) async throws -> Void) {
        self.delay = delay
        self._send = send
    }

    public func report(_ type: String, sessionId: String?, detail: [String: JSONValue], at date: Date = Date()) {
        guard AuditEvent.clientTypes.contains(type) else { return }
        let e = Waiting(type: type, ts: CloudTime.format(date), sessionId: sessionId, detail: detail)
        queue.async { [self] in
            if events.count >= Self.maxBatch, let i = events.lastIndex(where: { $0.isRepeat(of: e) }) {
                events[i].addUp(e)
            } else {
                events.append(e)
                makeRoom()
            }
            if inFlight == nil { scheduleFlush() }
        }
    }

    // MARK: The §9 client events

    /// `session.file_sent` / `session.file_received` (`count`, `bytes`, `names?`, `partial?`).
    public func files(sent: Bool, sessionId: String, count: Int, bytes: UInt64, names: [String], partial: Bool = false) {
        var d: [String: JSONValue] = ["count": .int(count), "bytes": .integer(Int64(clamping: bytes))]
        if includeFileNames, !names.isEmpty {
            let (names, omitted) = Self.fit(names)
            d["names"] = .array(names.map { .string($0) })
            if omitted > 0 { d["names_omitted"] = .int(omitted) }
        }
        if partial { d["partial"] = .bool(true) }
        report(sent ? "session.file_sent" : "session.file_received", sessionId: sessionId, detail: d)
    }

    /// `session.clipboard` (`direction`: `to_host`|`to_viewer`, `kind`: `text`|`image`, `bytes`).
    public func clipboard(sessionId: String, toHost: Bool, image: Bool, bytes: Int) {
        report("session.clipboard", sessionId: sessionId, detail: [
            "direction": .string(toHost ? "to_host" : "to_viewer"), "kind": .string(image ? "image" : "text"), "bytes": .int(bytes),
        ])
    }

    /// `session.local_end` (`by`: `host_user`|`viewer_user`).
    public func localEnd(sessionId: String, byHostUser: Bool) {
        report("session.local_end", sessionId: sessionId, detail: ["by": .string(byHostUser ? "host_user" : "viewer_user")])
    }

    /// `session.power`: the host accepted this command (`PowerAction.auditName`).
    public func power(sessionId: String, action: String) {
        report("session.power", sessionId: sessionId, detail: ["action": .string(action)])
    }

    /// `session.privacy_screen`: the host's screens went black, or show something again (`ended`: why).
    public func privacyScreen(sessionId: String, ended: String?) {
        report("session.privacy_screen", sessionId: sessionId, detail: ended.map { ["on": .bool(false), "reason": .string($0)] } ?? ["on": .bool(true)])
    }

    public func error(code: String, message: String, sessionId: String? = nil) {
        let message = String(String.UnicodeScalarView(message.unicodeScalars.prefix(500)))
        report("client.error", sessionId: sessionId, detail: [
            "code": .string(Self.shorten(code, to: Self.codeBytes)), "message": .string(Self.shorten(message, to: Self.messageBytes)),
        ])
    }

    /// Sends the next batch now; `done` after the attempt.
    public func flush(_ done: (() -> Void)? = nil) {
        queue.async { [self] in flushOnQueue(done) }
    }

    /// Events that wait, those being sent included.
    public var queuedCount: Int { queue.sync { events.count + (inFlight ?? 0) } }

    /// Quitting: sends everything queued, batch after batch, waiting at most `timeout` (events from
    /// the last seconds must reach the cloud, but a dead network must not hang the exit). True
    /// when nothing is left. Blocks; never call it on the audit queue.
    @discardableResult
    public func drain(timeout: TimeInterval) -> Bool {
        let deadline = DispatchTime.now() + timeout
        while true {
            if queue.sync(execute: { events.isEmpty && inFlight == nil && dropped.total == 0 }) { return true }
            let sem = DispatchSemaphore(value: 0)
            flush { sem.signal() }
            guard sem.wait(timeout: deadline) == .success else { return false }
            // A failed attempt keeps the events: give up rather than spin.
            if queue.sync(execute: { failed }) { return false }
        }
    }

    /// A `4xx` other than `401` and `429`: sending the batch again can't succeed.
    public static func isRejected(_ e: CloudError) -> Bool {
        guard let st = e.status else { return false }
        return (400..<500).contains(st) && st != 401 && st != 429
    }

    // MARK: Fitting the cloud's limits

    static func sum(_ a: Int64, _ b: Int64) -> Int64 {
        let (n, over) = a.addingReportingOverflow(b)
        return over ? .max : n
    }

    /// Bytes `c` takes in a JSON string as the cloud measures it (`JSON.stringify`, UTF-8).
    private static func jsonLength(_ c: Unicode.Scalar) -> Int {
        switch c {
        case "\"", "\\", "\u{8}", "\t", "\n", "\u{c}", "\r": return 2
        case _ where c.value < 0x20: return 6
        default: return UTF8.width(c)
        }
    }

    static func jsonLength(_ s: String) -> Int { s.unicodeScalars.reduce(0) { $0 + jsonLength($1) } }

    /// Encoded bytes of a list of names (quotes and commas included).
    static func namesLength(_ lengths: [Int]) -> Int { lengths.reduce(0) { $0 + $1 + 3 } }

    /// `s` in at most `max` encoded bytes: the middle goes, so a name keeps its extension.
    static func shorten(_ s: String, to max: Int) -> String {
        guard jsonLength(s) > max else { return s }
        let room = Swift.max(0, max - 3)  // "…"
        func take<S: Sequence>(_ c: S, _ room: Int) -> [Unicode.Scalar] where S.Element == Unicode.Scalar {
            var used = 0
            return Array(c.prefix { used += jsonLength($0); return used <= room })
        }
        var out = String.UnicodeScalarView()
        out.append(contentsOf: take(s.unicodeScalars, room - room / 3))
        out.append("…")
        out.append(contentsOf: take(s.unicodeScalars.reversed(), room / 3).reversed())
        return String(out)
    }

    /// The names to report and how many were left out: the first `maxNames`, the longest ones
    /// shortened until all of them fit.
    static func fit(_ names: [String]) -> ([String], omitted: Int) {
        let kept = names.prefix(maxNames)
        let lengths = kept.map { jsonLength($0) }
        // With `maxNames` names, 69 bytes each always fit.
        var lo = namesBytes / maxNames - 3, hi = nameBytes
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if namesLength(lengths.map { min($0, mid) }) <= namesBytes { lo = mid } else { hi = mid - 1 }
        }
        return (kept.map { shorten($0, to: lo) }, names.count - kept.count)
    }

    // MARK: On `queue`

    /// Down to `maxQueued`, losing as little as possible: the oldest errors go first; then file
    /// events of the same session are folded together (nothing is lost but the detail of each);
    /// then clipboard and "ended by" events go, and a file event only if there is nothing else.
    private func makeRoom() {
        while events.count > Self.maxQueued {
            if dropOldest({ $0.type == "client.error" }) || foldFiles() { continue }
            _ = dropOldest { $0.type == "session.clipboard" } || dropOldest { !$0.isFile } || dropOldest { _ in true }
        }
    }

    private func dropOldest(_ which: (Waiting) -> Bool) -> Bool {
        guard let i = events.firstIndex(where: which) else { return false }
        dropped.add(events.remove(at: i))
        return true
    }

    /// Folds two consecutive file events of the same session, direction and `partial`: the oldest
    /// two whose names fit in one event, else the oldest two.
    private func foldFiles() -> Bool {
        struct Kind: Hashable { let type: String, sessionId: String?, partial: Bool }
        var last: [Kind: Int] = [:]
        var pair: (Int, Int)?
        for (i, e) in events.enumerated() where e.isFile {
            guard let j = last.updateValue(i, forKey: Kind(type: e.type, sessionId: e.sessionId, partial: e.isPartial)) else { continue }
            if events[j].names.count + e.names.count <= Self.maxNames, events[j].namesLength + e.namesLength <= Self.namesBytes {
                pair = (j, i)
                break
            }
            pair = pair ?? (j, i)
        }
        guard let (j, i) = pair else { return false }
        let later = events.remove(at: i)
        events[j].fold(later)
        return true
    }

    /// The next flush: at once when a batch is full, else after `delay`; not before the back-off.
    private func scheduleFlush() {
        guard !events.isEmpty || dropped.total > 0 else { return }
        var at = DispatchTime.now() + (events.count >= Self.maxBatch ? 0 : delay)
        if let lastSend { at = max(at, lastSend + min(delay, Self.gap)) }
        if let retryAt { at = max(at, retryAt) }
        if let flushAt, flushAt <= at { return }
        flushAt = at
        queue.asyncAfter(deadline: at) { [self, at] in
            guard flushAt == at else { return }  // an earlier one was scheduled since
            flushAt = nil
            if inFlight != nil { return }  // `finished` schedules the next
            if let retryAt, retryAt > .now() { return scheduleFlush() }
            flushOnQueue(nil)
        }
    }

    private func takeBatch() -> Batch? {
        var b = Batch()
        // The report isn't sent while a refused event is being looked for, so that its batch has
        // nothing else to blame.
        if dropped.total > 0, suspect == 0 || events.isEmpty {
            b.dropped = dropped
            dropped = Dropped()
        }
        let limit = min(suspect > 0 ? (suspect + 1) / 2 : Self.maxBatch, Self.maxBatch - (b.dropped == nil ? 0 : 1))
        var size = b.dropped == nil ? 16 : Self.reportBytes  // {"events":[]}
        var n = 0
        while n < events.count, n < limit {
            let length = ((try? JSONEncoder.cloud.encode(events[n].event))?.count ?? .max - 1) + 1
            if length > Self.maxBatchBytes - Self.reportBytes {
                log("audit: \(events[n].type) event too large to send; dropped")
                dropped.add(events.remove(at: n))
                continue
            }
            if size + length > Self.maxBatchBytes { break }
            size += length
            n += 1
        }
        b.events = Array(events.prefix(n))
        events.removeFirst(n)
        return b.events.isEmpty && b.dropped == nil ? nil : b
    }

    private func putBack(_ b: Batch) {
        events.insert(contentsOf: b.events, at: 0)
        if let d = b.dropped { dropped.merge(earlier: d) }
        makeRoom()
    }

    private func flushOnQueue(_ done: (() -> Void)?) {
        if inFlight != nil { if let done { waiters.append(done) }; return }
        guard let batch = takeBatch() else { return attempted(done) }
        inFlight = batch.events.count
        lastSend = .now()
        let send = self.send
        let body = batch.body
        Task {
            let problem: Error?
            do { try await send(body); problem = nil } catch { problem = error }
            queue.async { [self] in finished(batch, problem, done) }
        }
    }

    private func finished(_ batch: Batch, _ problem: Error?, _ done: (() -> Void)?) {
        inFlight = nil
        failed = false
        let n = batch.events.count
        if let e = problem as? CloudError, Self.isRejected(e) {
            if n > 1 {
                putBack(batch)
                suspect = n
            } else {
                suspect = 0
                retryAt = .now() + Self.refusedPause
                var b = batch
                if let bad = b.events.popLast() {
                    log("audit: Glide Cloud rejected a \(bad.type) event (\(e)); dropped")
                    dropped.add(bad)
                    putBack(b)  // the report, if it was with it: sent with the next
                } else {
                    log("audit: Glide Cloud rejected the report of dropped events (\(e))")
                }
            }
        } else if problem != nil {
            // Retry later (the cloud may be unreachable); keep the order. New events wait for the
            // back-off too.
            putBack(batch)
            failed = true
            retryAt = .now() + Self.retryAfter
        } else {
            suspect = max(0, suspect - n)
            retryAt = nil
        }
        // Go on right away until the event that was refused is found.
        if suspect > 0, !failed { return flushOnQueue(done) }
        scheduleFlush()
        attempted(done)
    }

    private func attempted(_ done: (() -> Void)?) {
        done?()
        let w = waiters
        waiters = []
        w.forEach { $0() }
    }
}

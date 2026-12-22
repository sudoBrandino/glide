import Foundation

/// Client audit events (docs/ENTERPRISE.md §9), batched to `POST /v1/audit`: at most 100 events
/// and 256 KiB per batch, sent a few seconds after the first queued event. A batch that failed
/// for a network error, `401`, `429` or `5xx` is retried later; one rejected with any other `4xx`
/// would be rejected again, so it is dropped and logged locally (§6.7). At most `maxQueued` events
/// wait (oldest dropped).
public final class AuditReporter: @unchecked Sendable {
    public static let maxBatch = 100
    public static let maxBatchBytes = 256 * 1024
    public static let maxQueued = 1000

    private let queue = DispatchQueue(label: "glide.cloud.audit")
    private var events: [AuditEvent] = []
    private var flushScheduled = false
    private var sending = false
    /// `flush` callers waiting for the batch in flight.
    private var waiters: [() -> Void] = []
    /// While a batch is being sent: how many of the events at the front of `events` belong to it
    /// (the cap can evict some of them meanwhile, and only these may be removed afterwards).
    private var inFlight = 0
    private let delay: TimeInterval
    /// After a failed send: no new attempt before this (new events don't cut the back-off short).
    private var retryAt: DispatchTime?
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
    /// Local log (dropped batches and events).
    public var log: (String) -> Void {
        get { props.withLock { _log } }
        set { props.withLock { _log = newValue } }
    }
    /// File names per event, and characters per name (same as Windows).
    public static let maxNames = 50, maxNameLength = 255

    public init(delay: TimeInterval = 5, send: @escaping (AuditBatch) async throws -> Void) {
        self.delay = delay
        self._send = send
    }

    public func report(_ type: String, sessionId: String?, detail: [String: JSONValue], at date: Date = Date()) {
        guard AuditEvent.clientTypes.contains(type) else { return }
        let e = AuditEvent(type: type, ts: CloudTime.format(date), sessionId: sessionId, detail: .object(detail))
        guard ((try? JSONEncoder.cloud.encode(e))?.count ?? Int.max) + 32 <= Self.maxBatchBytes else {
            log("audit: \(type) event too large to send; dropped")
            return
        }
        queue.async { [self] in
            events.append(e)
            if events.count > Self.maxQueued {
                let k = events.count - Self.maxQueued
                events.removeFirst(k)
                if sending { inFlight = max(0, inFlight - k) }
            }
            scheduleFlush()
        }
    }

    // MARK: The §9 client events

    /// `session.file_sent` / `session.file_received` (`count`, `bytes`, `names?`, `partial?`).
    public func files(sent: Bool, sessionId: String, count: Int, bytes: UInt64, names: [String], partial: Bool = false) {
        var d: [String: JSONValue] = ["count": .int(count), "bytes": .number(Double(bytes))]
        if includeFileNames, !names.isEmpty {
            d["names"] = .array(names.prefix(Self.maxNames).map { .string(String($0.prefix(Self.maxNameLength))) })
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

    public func error(code: String, message: String, sessionId: String? = nil) {
        report("client.error", sessionId: sessionId, detail: ["code": .string(code), "message": .string(String(message.prefix(500)))])
    }

    /// Sends what is queued now (e.g. before quitting); `done` after the attempt.
    public func flush(_ done: (() -> Void)? = nil) {
        queue.async { [self] in flushOnQueue(done) }
    }

    public var queuedCount: Int { queue.sync { events.count } }

    /// Quitting: sends everything queued, batch after batch, waiting at most `timeout` (events from
    /// the last seconds must reach the cloud, but a dead network must not hang the exit). True
    /// when nothing is left. Blocks; never call it on the audit queue.
    @discardableResult
    public func drain(timeout: TimeInterval) -> Bool {
        let deadline = DispatchTime.now() + timeout
        while true {
            let before = queuedCount
            if before == 0 { return true }
            let sem = DispatchSemaphore(value: 0)
            flush { sem.signal() }
            guard sem.wait(timeout: deadline) == .success else { return false }
            // A failed attempt keeps the events: give up rather than spin.
            if queuedCount >= before { return queuedCount == 0 }
        }
    }

    /// Splits `events` into batches within the count and size limits (oversized single events are
    /// dropped). Pure, for tests.
    public static func batches(_ events: [AuditEvent]) -> [AuditBatch] {
        var out: [AuditBatch] = []
        var cur: [AuditEvent] = []
        var size = 16
        let enc = JSONEncoder.cloud
        for e in events {
            let n = ((try? enc.encode(e))?.count ?? 0) + 1
            if n + 16 > maxBatchBytes { continue }
            if cur.count == maxBatch || size + n > maxBatchBytes {
                out.append(AuditBatch(events: cur))
                cur = []
                size = 16
            }
            cur.append(e)
            size += n
        }
        if !cur.isEmpty { out.append(AuditBatch(events: cur)) }
        return out
    }

    /// A `4xx` other than `401` and `429`: sending the batch again can't succeed.
    public static func isRejected(_ e: CloudError) -> Bool {
        guard let st = e.status else { return false }
        return (400..<500).contains(st) && st != 401 && st != 429
    }

    private func scheduleFlush() {
        guard !flushScheduled else { return }
        flushScheduled = true
        let at = max(DispatchTime.now() + delay, retryAt ?? .now())
        queue.asyncAfter(deadline: at) { [self] in
            flushScheduled = false
            flushOnQueue(nil)
        }
    }

    private func flushOnQueue(_ done: (() -> Void)?) {
        if sending { if let done { waiters.append(done) }; return }
        guard !events.isEmpty else { done?(); return }
        guard let first = Self.batches(events).first else { events = []; done?(); return }
        sending = true
        let n = first.events.count
        inFlight = n
        let send = self.send
        Task {
            var ok = true
            var drop: CloudError?
            do { try await send(first) } catch {
                ok = false
                if let e = error as? CloudError, Self.isRejected(e) { drop = e }
            }
            queue.async { [self] in
                sending = false
                defer { inFlight = 0 }
                if ok || drop != nil { retryAt = nil }
                if let e = drop {
                    log("audit: Glide Cloud rejected \(n) event(s) (\(e)); dropped: \(first.events.map(\.type).joined(separator: ", "))")
                    events.removeFirst(min(inFlight, events.count))
                    if !events.isEmpty { scheduleFlush() }
                } else if ok {
                    events.removeFirst(min(inFlight, events.count))
                    if !events.isEmpty { scheduleFlush() }
                } else {
                    // Retry later (the cloud may be unreachable); keep the order. New events
                    // wait for the back-off too.
                    retryAt = .now() + 30
                    scheduleFlush()
                }
                done?()
                let w = waiters
                waiters = []
                w.forEach { $0() }
            }
        }
    }
}

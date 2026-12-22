import Foundation
import GlideCore

/// A cloud that applies glide-cloud's checks on `POST /v1/audit`: one bad event refuses the whole
/// batch with `400`.
private final class StrictCloud: @unchecked Sendable {
    private let lock = NSLock()
    private var _accepted: [AuditEvent] = []
    private var _posts = 0
    private var _down = false
    let foreign: Set<String>
    init(foreign: Set<String> = []) { self.foreign = foreign }

    var posts: Int { lock.withLock { _posts } }
    var down: Bool { get { lock.withLock { _down } } set { lock.withLock { _down = newValue } } }
    func accepted(_ type: String) -> [JSONValue] { lock.withLock { _accepted.filter { $0.type == type }.map(\.detail) } }

    private func fits(_ e: AuditEvent) -> Bool {
        func string(_ v: JSONValue) -> Bool { (v.stringValue?.utf16.count ?? .max) <= 1024 }
        guard case let .object(d) = e.detail, d.count <= 32 else { return false }
        for (k, v) in d {
            guard k.allSatisfy({ $0 == "_" || ("a"..."z").contains($0) || ("0"..."9").contains($0) }) else { return false }
            switch v {
            case .integer, .number, .bool: break
            case let .array(a): guard a.count <= 100, a.allSatisfy(string) else { return false }
            default: guard string(v) else { return false }
            }
        }
        // As the cloud measures it: control characters are 6 bytes, everything else UTF-8.
        let bytes = ((try? JSONEncoder.cloud.encode(e.detail))?.count ?? .max)
        return bytes <= 4096 && !foreign.contains(e.sessionId ?? "")
    }

    func send(_ b: AuditBatch) throws {
        try lock.withLock {
            if _down { throw CloudError.transport("no network") }
            _posts += 1
            guard b.events.count <= 100, try JSONEncoder.cloud.encode(b).count <= 256 << 10, b.events.allSatisfy(fits) else {
                throw CloudError.http(status: 400, code: "invalid_request", message: "")
            }
            _accepted += b.events
        }
    }

    func reporter(delay: TimeInterval = 60) -> AuditReporter { AuditReporter(delay: delay) { try self.send($0) } }
}

private func int(_ d: JSONValue, _ key: String) -> Int { Int(d[key]?.doubleValue ?? 0) }
private func names(_ d: JSONValue) -> [String] { if case let .array(a)? = d["names"] { return a.compactMap(\.stringValue) }; return [] }

/// What the other end of a session does can't cost an organization audit events: long names,
/// refused events and floods (the same tests as in `cloud/audit.rs`).
func auditLimitTests() {
    // Any names a file system allows give an event the cloud accepts.
    for (what, c, length, n) in [("ascii", "x", 255, 50), ("cjk", "日", 255, 50), ("emoji", "📄", 130, 60), ("control", "\u{1}", 255, 50), ("quotes", "\"", 255, 200), ("one", "\u{1}", 255, 1),
                                 ("combining", "e\u{301}\u{302}\u{303}\u{304}", 255, 50)] {
        let cloud = StrictCloud(), r = cloud.reporter()
        let list = (0..<n).map { String(format: "%03d", $0) + String(repeating: c, count: length - 7) + ".pdf" }
        r.files(sent: true, sessionId: "ses_1", count: n, bytes: 7, names: list)
        r.localEnd(sessionId: "ses_1", byHostUser: true)
        r.drain(timeout: 10)
        let got = cloud.accepted("session.file_sent")
        check(got.count == 1 && int(got[0], "count") == n && names(got[0]).first?.hasPrefix("000") == true && names(got[0]).allSatisfy { $0.hasSuffix(".pdf") }
              && names(got[0]).count + int(got[0], "names_omitted") == n && cloud.accepted("session.local_end").count == 1, "audit: \(n) long names (\(what)) fit the cloud's limit")
    }

    // An event the cloud refuses takes no other with it, and is reported.
    do {
        let cloud = StrictCloud(foreign: ["ses_other"]), r = cloud.reporter()
        for i in 0..<350 { r.files(sent: true, sessionId: i % 70 == 5 ? "ses_other" : "ses_1", count: 1, bytes: UInt64(i), names: ["\(i).txt"]) }
        let all = r.drain(timeout: 20)
        let bytes = cloud.accepted("session.file_sent").map { int($0, "bytes") }
        check(all && bytes == (0..<350).filter { $0 % 70 != 5 }, "audit: only the refused events are dropped, the others arrive in order (\(bytes.count))")
        let reports = cloud.accepted("client.error")
        check(reports.allSatisfy { $0["code"] == .string("audit_dropped") } && reports.reduce(0) { $0 + int($1, "session_file_sent") } == 5 && reports.reduce(0) { $0 + int($1, "dropped") } == 5,
              "audit: the dropped events are counted and reported")
        check(cloud.posts < 80, "audit: …in a bounded number of requests (\(cloud.posts))")
    }

    // A flood of other events while the cloud can't be reached pushes no file event out.
    do {
        let cloud = StrictCloud(), r = cloud.reporter()
        cloud.down = true
        r.files(sent: true, sessionId: "ses_1", count: 3, bytes: 300, names: ["plans.pdf"])
        for i in 0..<5000 {
            r.clipboard(sessionId: "ses_1", toHost: i % 2 == 0, image: false, bytes: 1)
            r.error(code: "relay", message: "error \(i)", sessionId: "ses_1")
        }
        r.files(sent: false, sessionId: "ses_1", count: 1, bytes: 10, names: ["last.txt"])
        check(!r.drain(timeout: 10) && r.queuedCount <= AuditReporter.maxQueued, "audit: the queue stays bounded (\(r.queuedCount))")
        cloud.down = false
        check(r.drain(timeout: 20), "audit: sent once the cloud is back")
        check(cloud.accepted("session.file_sent") == [.object(["count": .int(3), "bytes": .int(300), "names": .array([.string("plans.pdf")])])] && cloud.accepted("session.file_received").count == 1,
              "audit: a flood of other events pushes no file event out")
        check(cloud.accepted("session.clipboard").reduce(0) { $0 + int($1, "bytes") } == 5000, "audit: merged clipboard events keep their total")
        let reports = cloud.accepted("client.error").filter { $0["code"] == .string("audit_dropped") }
        let errors = cloud.accepted("client.error").count - reports.count
        check(reports.reduce(errors) { $0 + int($1, "client_error") } == 5000, "audit: each error is sent or counted (\(errors) sent)")
    }

    // More transfers than the queue holds: none is lost, they are folded together.
    do {
        let cloud = StrictCloud(), r = cloud.reporter()
        cloud.down = true
        r.localEnd(sessionId: "ses_0", byHostUser: true)
        var listed = 0
        for i in 0..<3000 {
            // Small ones, which fit together, then ones that don't.
            let list = i < 1500 ? ["\(i).txt"] : (0..<12).map { "\(i) \($0)" + String(repeating: "x", count: 240) }
            listed += list.count
            r.files(sent: i % 3 != 0, sessionId: "ses_1", count: 1, bytes: 2, names: list, partial: i % 2 == 0)
        }
        _ = r.drain(timeout: 60)
        check(r.queuedCount <= AuditReporter.maxQueued, "audit: a flood of transfers stays bounded (\(r.queuedCount))")
        cloud.down = false
        check(r.drain(timeout: 20), "audit: …and is sent")
        let all = cloud.accepted("session.file_sent") + cloud.accepted("session.file_received")
        check(all.reduce(0) { $0 + int($1, "count") } == 3000 && all.reduce(0) { $0 + int($1, "bytes") } == 6000 && all.reduce(0) { $0 + max(1, int($1, "events")) } == 3000,
              "audit: a flood of transfers keeps every file and byte")
        check(all.reduce(0) { $0 + names($1).count + int($1, "names_omitted") } == listed, "audit: each name is listed or counted")
        check(cloud.accepted("session.local_end").count == 1 && cloud.accepted("client.error").isEmpty, "audit: nothing had to be dropped")
    }

    // A full batch is sent at once, not after the delay.
    do {
        let cloud = StrictCloud(), r = cloud.reporter(delay: 60)
        for i in 0..<100 { r.localEnd(sessionId: "ses_\(i)", byHostUser: true) }
        check(waitUntil(10) { cloud.accepted("session.local_end").count == 100 }, "audit: a full batch is sent at once")
        for i in 0..<100 { r.localEnd(sessionId: "ses_\(i)", byHostUser: true) }
        check(waitUntil(10) { cloud.accepted("session.local_end").count == 200 }, "audit: …and the next one shortly after")
    }
}

import CryptoKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// PRIVACY.md promises that no log names a file. One word is in every name here, in transfers that go
/// well and in transfers that fail, and then it is looked for in everything that was logged.
/// (`no_log_names_a_file` in windows/src/files.rs does the same for the PC.)
@Suite struct LogPrivacyTests {
    final class Sent: @unchecked Sendable {
        private let lock = NSLock()
        private var messages: [FileMessage] = []
        func add(_ m: FileMessage) { lock.withLock { messages.append(m) } }
        /// The number of the offer that was sent. (All sessions of this process count together.)
        var offered: UInt32? {
            lock.withLock { messages.compactMap { if case let .offer(id, _, _) = $0 { return id }; return nil }.last }
        }
        func wait(_ what: String, _ f: ([FileMessage]) -> Bool) {
            for _ in 0..<2000 { if f(lock.withLock { messages }) { return }; usleep(5_000) }
            Issue.record("never sent: \(what)")
        }
    }

    /// What is written to stderr meanwhile. Suites that run at the same time are in it too.
    static func logged(_ run: () throws -> Void) throws -> String {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-log-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: file) }
        let fd = open(file.path, O_CREAT | O_RDWR | O_APPEND, 0o600), before = dup(STDERR_FILENO)
        try #require(fd >= 0 && before >= 0 && dup2(fd, STDERR_FILENO) >= 0)
        defer { close(fd); close(before) }
        do {
            defer { dup2(before, STDERR_FILENO) }
            try run()
        }
        let all = try Data(contentsOf: file)
        // The other suites' part belongs in the test run's output.
        try FileHandle(fileDescriptor: STDERR_FILENO).write(contentsOf: all)
        return String(decoding: all, as: UTF8.self)
    }

    @Test func noLogNamesAFile() throws {
        let word = "divorce-papers"
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-\(word)-\(UUID().uuidString)")
        let file = dir.appendingPathComponent("\(word).txt"), link = dir.appendingPathComponent("\(word)-link")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let text = Data("text".utf8), sha = Data(SHA256.hash(data: text))
        try text.write(to: file)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)

        let log = try Self.logged {
            var config = HostFileConfig()
            config.downloadDir = dir.appendingPathComponent("\(word)-in")
            config.limits = FileLimits(maxTotalBytes: 100, maxFiles: 5)
            let sent = Sent()
            let files = SessionFiles(sessionId: 0, viewerName: "test", config: config,
                                     capsFlags: FileMessage.capsReceive | FileMessage.capsSend | FileMessage.capsClip,
                                     send: { m, done in sent.add(m); done?() }, backlog: { 0 })
            // From the viewer: saved, damaged, and too large.
            for (id, sum) in [(UInt32(1), sha), (2, Data(count: 32))] {
                files.handle(.offer(id: id, totalBytes: 4, files: [FileEntry(path: "\(word)/\(word).doc", size: 4, mtimeMs: 0)]))
                files.handle(.chunk(id: id, index: 0, offset: 0, data: text))
                files.handle(.end(id: id, index: 0, sha256: sum))
            }
            sent.wait("done") { $0.contains(.done(id: 1, files: 1)) }
            sent.wait("damaged") { $0.contains { if case .cancel(2, _, _) = $0 { return true }; return false } }
            files.handle(.offer(id: 3, totalBytes: 1000, files: [FileEntry(path: "\(word).zip", size: 1000, mtimeMs: 0)]))
            sent.wait("declined") { $0.contains { if case let .answer(3, status, _) = $0 { return status != 0 }; return false } }

            // To the viewer: saved there, with a link left out; then one that isn't there.
            files.send([file, link])
            sent.wait("offer") { $0.contains { if case .offer = $0 { return true }; return false } }
            let id = try #require(sent.offered)
            files.handle(.answer(id: id, status: FileStatus.ok, detail: ""))
            sent.wait("contents") { $0.contains { if case .end(id, _, _) = $0 { return true }; return false } }
            files.handle(.done(id: id, files: 1))
            files.send([dir.appendingPathComponent("\(word)-gone")])
            while files.engine.busy { usleep(1_000) }

            // Copied, pasted there, and then changed.
            let copied = try #require(files.copied)
            copied.announce([file, link])
            files.handle(.clipList(clip: 1))
            files.handle(.clipFetch(id: FileMessage.fetchIdBits | 1, clip: 1, first: 0))
            sent.wait("pasted contents") { $0.contains { if case .end(FileMessage.fetchIdBits | 1, _, _) = $0 { return true }; return false } }
            files.handle(.done(id: FileMessage.fetchIdBits | 1, files: 1))
            copied.queue.sync {}
            try Data("other text".utf8).write(to: file)
            files.handle(.clipFetch(id: FileMessage.fetchIdBits | 2, clip: 1, first: 0))
            sent.wait("changed") { $0.contains { if case let .cancel(FileMessage.fetchIdBits | 2, _, detail) = $0 { return detail.contains(word) }; return false } }
            let done = DispatchSemaphore(value: 0)
            files.stop { done.signal() }
            #expect(done.wait(timeout: .now() + 10) == .success)
        }
        // It did log, and about each of these.
        for line in ["files: received 1 file", "files: a transfer failed", "files: viewer saved 1 file", "files: a note about a transfer", "files: pasted on the viewer: 1 file"] {
            #expect(log.contains(line), "nothing logged “\(line)”")
        }
        #expect(!log.contains(word), "\(log.split(separator: "\n").filter { $0.contains(word) }.joined(separator: "\n"))")
    }
}

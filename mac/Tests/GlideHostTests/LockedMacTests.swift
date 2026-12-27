import AppKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// A locked Mac gives a viewer nothing that was copied before the lock.
@Suite struct LockedMacTests {
    @Test func whatMacOSSays() {
        let atScreen = kCGSessionOnConsoleKey as String
        #expect(ScreenLock.isLocked(nil), "macOS doesn't say")
        #expect(!ScreenLock.isLocked([atScreen: true]))
        #expect(ScreenLock.isLocked([atScreen: true, "CGSSessionScreenIsLocked": true]))
        #expect(!ScreenLock.isLocked([atScreen: true, "CGSSessionScreenIsLocked": false]))
        #expect(ScreenLock.isLocked([atScreen: false]), "another user is at the screen")
        #expect((ScreenLock.answer ?? true) == ScreenLock.isLocked, "without an answer it counts as locked")
    }

    /// A screen saver counts as locked at once, but the password is due only after the delay from the settings.
    @Test func aScreenSaverIsNoLockYet() {
        let atScreen = kCGSessionOnConsoleKey as String, locked: [String: Any] = [atScreen: true, "CGSSessionScreenIsLocked": true]
        let saver = locked.merging(["CGSSessionScreenLockedTime": 1300]) { $1 }
        #expect(ScreenLock.isLocked(saver) && !ScreenLock.needsPassword(saver, now: 1000) && !ScreenLock.needsPassword(saver, now: 1298))
        #expect(ScreenLock.needsPassword(saver, now: 1299) && ScreenLock.needsPassword(saver, now: 1300) && ScreenLock.needsPassword(saver, now: 9000))
        #expect(ScreenLock.needsPassword(locked, now: 1000), "macOS doesn't say when")
        #expect(ScreenLock.needsPassword(locked.merging(["CGSSessionScreenLockedTime": "later"]) { $1 }, now: 1000), "nor so that we understand it")
        #expect(!ScreenLock.needsPassword([atScreen: true], now: 1000))
        #expect(ScreenLock.needsPassword(saver.merging([atScreen: false]) { $1 }, now: 1000), "another user is at the screen")
        #expect(ScreenLock.needsPassword(nil, now: 1000))
    }

    /// Locked by Glide while a screen saver runs: macOS doesn't correct the time.
    @Test func aLockBeneathAScreenSaverCounts() {
        func saver(_ due: Int) -> [String: Any] {
            [kCGSessionOnConsoleKey as String: true, "CGSSessionScreenIsLocked": true, "CGSSessionScreenLockedTime": due]
        }
        let open: [String: Any] = [kCGSessionOnConsoleKey as String: true]
        LockNow.tookLock(open)
        #expect(!LockNow.isLocked(open, now: 1000) && !LockNow.isLocked(saver(1300), now: 1000) && LockNow.isLocked(saver(1000), now: 1000))
        LockNow.tookLock(saver(1300))
        #expect(LockNow.isLocked(saver(1300), now: 1000) && LockNow.isLocked(saver(1300), now: 1001))
        #expect(!LockNow.isLocked(saver(1360), now: 1060), "somebody signed in, and the next screen saver is only one again")
        #expect(!LockNow.isLocked(open, now: 1000))
    }

    @Test func whatTheViewerHears() {
        let atScreen = kCGSessionOnConsoleKey as String
        #expect(ScreenLock.shows([atScreen: true]) == .desktop)
        #expect(ScreenLock.shows([atScreen: true, "CGSSessionScreenIsLocked": true]) == HostScreenState(screen: .lock, access: [.shown, .input]))
        for unclear: [String: Any]? in [nil, [:], [atScreen: false], ["CGSSessionScreenIsLocked": true], [atScreen: false, "CGSSessionScreenIsLocked": true]] {
            #expect(ScreenLock.shows(unclear) == nil)
        }
    }

    @Test @MainActor func copiedFilesStayUntilItIsUnlocked() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-locked-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let file = dir.appendingPathComponent("note.txt")
        try Data("secret".utf8).write(to: file)
        let pasteboard = NSPasteboard.withUniqueName()
        pasteboard.clearContents()
        pasteboard.writeObjects([file as NSURL])

        let sent = Sent()
        var locked = true
        let files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), send: { m, _ in sent.add(m) }, backlog: { 0 })
        files.pasteboard = pasteboard
        files.isLocked = { locked }
        defer {
            files.stop()
            pasteboard.releaseGlobally()
            try? FileManager.default.removeItem(at: dir)
        }

        files.handle(.pull)
        #expect(try await ViewerClipboardTests.wait { !sent.all.isEmpty })
        try await Task.sleep(for: .milliseconds(200))
        guard sent.all.count == 1, case let .pullResult(status, detail) = sent.all[0] else { Issue.record("\(sent.all)"); return }
        #expect(status == FileStatus.declined && detail == "The other computer is locked")

        locked = false
        files.handle(.pull)
        #expect(try await ViewerClipboardTests.wait { sent.all.contains { if case .offer = $0 { true } else { false } } })
    }

    /// Files that somebody copied are what is on the clipboard.
    @Test func copiedFilesStayWhileClipboardSyncIsOff() async throws {
        let sent = Sent()
        let files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), clipboardOn: false, send: { m, _ in sent.add(m) }, backlog: { 0 })
        defer { files.stop() }
        files.isLocked = { Issue.record("nothing else is looked at"); return true }
        files.handle(.pull)
        #expect(try await ViewerClipboardTests.wait { !sent.all.isEmpty })
        guard sent.all.count == 1, case let .pullResult(status, detail) = sent.all[0] else { Issue.record("\(sent.all)"); return }
        #expect(status == FileStatus.declined && detail == SessionFiles.clipboardOff)
    }

    /// A session whose viewer pastes: two files were copied, the first larger than what is sent
    /// without an acknowledgement.
    private final class Paste {
        static let first = Int(FileMessage.sendWindow) + 100_000
        let sent = Sent()
        let mac = Lock()
        let files: SessionFiles
        private let dir: URL

        init() throws {
            let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-locked-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            self.dir = dir
            let urls = ["a.bin", "b.txt"].map { dir.appendingPathComponent($0) }
            try Data(count: Self.first).write(to: urls[0])
            try Data("secret".utf8).write(to: urls[1])
            files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), capsFlags: FileMessage.capsSend | FileMessage.capsClip,
                                 send: { [sent] m, gone in sent.add(m); gone?() }, backlog: { 0 })
            files.isLocked = { [mac] in mac.locked }
            files.copied?.announce(urls)
        }

        deinit {
            files.stop()
            try? FileManager.default.removeItem(at: dir)
        }

        func fetch(_ n: UInt32) -> UInt32 { 0xC000_0000 | n }
        /// Everything asked for until now was answered.
        func settle() { files.copied?.queue.sync {} }

        /// The answer to a new request for the list.
        func list() -> (status: UInt8, detail: String, files: Int)? {
            settle()
            let before = sent.all.count
            files.handle(.clipList(clip: 1))
            settle()
            for case let .clipListing(1, status, detail, _, files) in sent.all.dropFirst(before) { return (status, detail, files.count) }
            return nil
        }
        func cancelled(_ id: UInt32) -> [String] { sent.cancelled(id) }
        func ends(_ id: UInt32) -> [UInt32] { sent.ends(id) }
        func bytes(_ id: UInt32, _ file: UInt32) -> Int { sent.bytes(id, file) }
    }

    private static let refused = "\(FileStatus.declined) The other computer is locked"

    @Test func aLockedMacListsNothing() throws {
        let p = try Paste()
        p.mac.locked = true
        let no = try #require(p.list())
        #expect(no.status == FileStatus.declined && no.detail == "The other computer is locked" && no.files == 0)

        p.mac.locked = false
        let yes = try #require(p.list())
        #expect(yes.status == FileStatus.ok && yes.files == 2, "the same copy, once it is unlocked")

        p.mac.locked = true
        let again = try #require(p.list())
        #expect(again.status == FileStatus.declined && again.files == 0, "listed before the lock, asked for again")
    }

    /// Reading a large folder takes a while.
    @Test func lockedWhileTheListIsMade() throws {
        let p = try Paste()
        var asked = 0
        p.files.isLocked = { asked += 1; return asked > 1 }
        let no = try #require(p.list())
        #expect(asked == 2)
        #expect(no.status == FileStatus.declined && no.detail == "The other computer is locked" && no.files == 0, "no names")

        p.files.isLocked = { false }
        p.files.handle(.clipFetch(id: p.fetch(1), clip: 1, first: 1))
        p.settle()
        #expect(p.cancelled(p.fetch(1)).count == 1 && p.bytes(p.fetch(1), 1) == 0, "that was no list, so there are no contents yet")
        #expect(p.list()?.files == 2)
    }

    @Test func lockedBetweenTheListAndTheContents() throws {
        let p = try Paste()
        #expect(p.list()?.status == FileStatus.ok)
        p.mac.locked = true
        p.files.handle(.clipFetch(id: p.fetch(1), clip: 1, first: 1))
        p.settle()
        #expect(p.cancelled(p.fetch(1)) == [Self.refused])
        #expect(p.bytes(p.fetch(1), 1) == 0)
        #expect(p.files.progress.isEmpty)
        p.files.handle(.clipFetch(id: p.fetch(3), clip: 9, first: 0))
        p.settle()
        #expect(p.cancelled(p.fetch(3)) == [Self.refused], "it doesn't say either which copies it knows")

        p.mac.locked = false
        p.files.handle(.clipFetch(id: p.fetch(2), clip: 1, first: 1))
        p.settle()
        #expect(p.ends(p.fetch(2)) == [1] && p.bytes(p.fetch(2), 1) == 6 && p.cancelled(p.fetch(2)).isEmpty)
    }

    @Test func lockedInTheMiddleOfAPaste() throws {
        let p = try Paste()
        #expect(p.list()?.status == FileStatus.ok)
        let id = p.fetch(1)
        p.files.handle(.clipFetch(id: id, clip: 1, first: 0))
        p.settle()
        let before = p.bytes(id, 0)
        #expect(before > 0 && before < Paste.first && p.ends(id).isEmpty, "it waits for the viewer in the first file")

        p.mac.locked = true
        p.files.handle(.ack(id: id, bytes: UInt64(before)))
        p.settle()
        #expect(p.bytes(id, 0) == Paste.first && p.ends(id) == [0], "the file on its way arrives whole")
        #expect(p.bytes(id, 1) == 0 && p.cancelled(id) == [Self.refused], "the next one isn't started, and the viewer is told")
        #expect(p.files.progress.isEmpty)

        p.mac.locked = false
        p.files.handle(.clipFetch(id: p.fetch(2), clip: 1, first: 1))
        p.settle()
        #expect(p.ends(p.fetch(2)) == [1] && p.cancelled(p.fetch(2)).isEmpty, "the rest, once it is unlocked")
    }

    /// The same for the files that the viewer gets with its "get the copied files" (`FilePull`).
    @Test @MainActor func lockedInTheMiddleOfAPull() async throws {
        let p = try Pull()
        p.files.handle(.pull)
        try #require(try await ViewerClipboardTests.wait { p.offers.count == 1 })
        let id = p.offers[0]
        p.files.handle(.answer(id: id, status: FileStatus.ok, detail: ""))
        p.settle()
        let before = p.sent.bytes(id, 0)
        #expect(before > 0 && before < Paste.first && p.sent.ends(id).isEmpty, "it waits for the viewer in the first file")

        p.mac.locked = true
        p.files.handle(.ack(id: id, bytes: UInt64(before)))
        p.settle()
        #expect(p.sent.bytes(id, 0) == Paste.first && p.sent.ends(id) == [0], "the file on its way arrives whole")
        #expect(p.sent.bytes(id, 1) == 0 && p.sent.cancelled(id) == [Self.refused], "the next one isn't started, and the viewer is told")
        #expect(p.files.progress.isEmpty)

        p.mac.locked = false
        p.files.handle(.pull)
        try #require(try await ViewerClipboardTests.wait { p.offers.count == 2 }, "asked for again, once it is unlocked")
        #expect(p.take(p.offers[1]) == [0, 1])
    }

    /// Both files are sent by the person at this Mac. The viewer's pull has to wait for that.
    @Test @MainActor func lockedWhileAPullWaits() async throws {
        let p = try Pull()
        p.files.send(p.urls)
        try #require(try await ViewerClipboardTests.wait { p.offers.count == 1 })
        p.files.handle(.pull)
        #expect(try await ViewerClipboardTests.wait { p.results == ["\(FileStatus.ok) "] })
        p.settle()
        p.mac.locked = true
        #expect(p.offers.count == 1)
        #expect(p.take(p.offers[0]) == [0, 1], "what somebody here sent arrives, locked or not")
        #expect(try await ViewerClipboardTests.wait { p.results.count == 2 })
        #expect(p.results == ["\(FileStatus.ok) ", Self.refused] && p.offers.count == 1, "nothing of the pull, not even the names")
        #expect(p.files.progress.isEmpty)
    }

    private final class Pull {
        let sent = Sent()
        let mac = Lock()
        let files: SessionFiles
        let urls: [URL]
        private let dir: URL
        private let pasteboard = NSPasteboard.withUniqueName()

        init() throws {
            let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-locked-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            self.dir = dir
            urls = ["a.bin", "b.txt"].map { dir.appendingPathComponent($0) }
            try Data(count: Paste.first).write(to: urls[0])
            try Data("secret".utf8).write(to: urls[1])
            pasteboard.clearContents()
            pasteboard.writeObjects(urls.map { $0 as NSURL })
            files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), send: { [sent] m, gone in sent.add(m); gone?() }, backlog: { 0 })
            files.pasteboard = pasteboard
            files.isLocked = { [mac] in mac.locked }
        }

        deinit {
            files.stop()
            pasteboard.releaseGlobally()
            try? FileManager.default.removeItem(at: dir)
        }

        func settle() { files.engine.queue.sync {} }
        var offers: [UInt32] { sent.all.compactMap { if case let .offer(id, _, _) = $0 { id } else { nil } } }
        var results: [String] { sent.all.compactMap { if case let .pullResult(status, detail) = $0 { "\(status) \(detail)" } else { nil } } }

        /// The viewer takes all of it. The files that arrived whole.
        func take(_ id: UInt32) -> [UInt32] {
            files.handle(.answer(id: id, status: FileStatus.ok, detail: ""))
            settle()
            files.handle(.ack(id: id, bytes: UInt64(sent.bytes(id, 0) + sent.bytes(id, 1))))
            settle()
            files.handle(.done(id: id, files: 2))
            settle()
            return sent.cancelled(id).isEmpty ? sent.ends(id) : []
        }
    }

    final class Lock: @unchecked Sendable {
        private let lock = NSLock()
        private var on = false
        var locked: Bool {
            get { lock.withLock { on } }
            set { lock.withLock { on = newValue } }
        }
    }

    final class Sent: @unchecked Sendable {
        private let lock = NSLock()
        private var messages: [FileMessage] = []
        func add(_ m: FileMessage) { lock.withLock { messages.append(m) } }
        var all: [FileMessage] { lock.withLock { messages } }

        func cancelled(_ id: UInt32) -> [String] { all.compactMap { if case let .cancel(i, reason, detail) = $0, i == id { return "\(reason) \(detail)" }; return nil } }
        func ends(_ id: UInt32) -> [UInt32] { all.compactMap { if case let .end(i, file, _) = $0, i == id { return file }; return nil } }
        func bytes(_ id: UInt32, _ file: UInt32) -> Int { all.reduce(0) { if case let .chunk(i, f, _, d) = $1, i == id, f == file { return $0 + d.count }; return $0 } }
    }
}

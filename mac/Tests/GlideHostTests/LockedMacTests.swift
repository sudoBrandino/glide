import AppKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// A locked Mac gives a viewer nothing that was copied before the lock.
@Suite struct LockedMacTests {
    @Test func whatMacOSSays() {
        let atScreen = kCGSessionOnConsoleKey as String
        #expect(!ScreenLock.isLocked(nil))
        #expect(!ScreenLock.isLocked([atScreen: true]))
        #expect(ScreenLock.isLocked([atScreen: true, "CGSSessionScreenIsLocked": true]))
        #expect(!ScreenLock.isLocked([atScreen: true, "CGSSessionScreenIsLocked": false]))
        #expect(ScreenLock.isLocked([atScreen: false]), "another user is at the screen")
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

    final class Sent: @unchecked Sendable {
        private let lock = NSLock()
        private var messages: [FileMessage] = []
        func add(_ m: FileMessage) { lock.withLock { messages.append(m) } }
        var all: [FileMessage] { lock.withLock { messages } }
    }
}

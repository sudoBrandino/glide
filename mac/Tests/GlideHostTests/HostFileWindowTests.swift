import Foundation
@testable import GlideCore
import Testing

/// The host's end of the file window (PROTOCOL.md §15.4, §15.5): the switch, the lock, and files both ways.
@Suite struct HostFileWindowTests {
    typealias Box = FilesGoOnTests.Box

    final class Rig: @unchecked Sendable {
        let files: FilesGoOnTests.Rig, line: FilesGoOnTests.Session
        let allowed = Box(true), locked = Box(false), looks = Box(0)
        let said = Box([FolderMessage]())
        /// Parts of a listing whose sending isn't done yet.
        let held = Box([() -> Void]()), holds = Box(false)
        let window: HostFileWindow

        init(get: Bool = true, put: Bool = true) throws {
            files = try FilesGoOnTests.Rig()
            line = files.connect(.never)
            for d in ["home/In", "home/Own"] { try FileManager.default.createDirectory(at: files.url(d), withIntermediateDirectories: true) }
            try Data("key".utf8).write(to: files.url("home/Own/key"))
            try Data("one".utf8).write(to: files.url("home/one.txt"))
            let places = HostFolders.Places(starts: [("home", files.url("home"))], own: [files.url("home/Own")])
            let host = HostFileWindow.Host(allowed: { [allowed] in allowed.now }, locked: { [locked] in locked.now }, looked: { [looks] in looks.with { $0 += 1 } })
            window = HostFileWindow(places, ways: .init(get: get, put: put), engine: line.host, host: host) { [said, held, holds, line] m, sent in
                line.viewer.heard(m)
                said.with { $0.append(m) }
                guard let sent else { return }
                if holds.now { held.with { $0.append(sent) } } else { sent() }
            }
        }

        /// The first answer to `request` that `f` takes.
        func answer<R>(_ request: UInt32, _ f: @escaping (FolderMessage) -> R?) async throws -> R {
            let got = Box<R?>(nil)
            try await FilesGoOnTests.eventually("an answer to \(request)") {
                got.with { $0 = self.said.now.lazy.compactMap(f).first; return $0 != nil }
            }
            return try #require(got.now)
        }

        func result(_ request: UInt32) async throws -> (status: UInt8, detail: String, id: UInt32) {
            try await answer(request) { if case .result(request, let s, let d, let id) = $0 { (s, d, id) } else { nil } }
        }

        /// The last part and its status, with the entries of all.
        func listing(_ request: UInt32, _ folder: UInt32) async throws -> (status: UInt8, detail: String, entries: [FolderEntry]) {
            window.handle(.open(request: request, folder: folder, flags: 0))
            let end = try await answer(request) { if case .listing(request, let s, let d, false, _) = $0 { (s, d) } else { nil } }
            let all = said.now.flatMap { m -> [FolderEntry] in if case .listing(request, _, _, _, let e) = m { e } else { [] } }
            return (end.0, end.1, all)
        }

        func home() async throws -> [FolderEntry] {
            let start = try #require(try await listing(901, FolderMessage.start).entries.first)
            return try await listing(902, start.id).entries
        }

        func end() async { window.stop(); await files.hangUp(line, lost: false) }
    }

    @Test func theSwitchAndTheLockCountForEverything() async throws {
        let r = try Rig(), l = try await r.home()
        #expect(Set(l.map(\.name)) == ["In", "one.txt"] && r.looks.now == 1)
        let dir = try HostFoldersTests.id(l, "In"), one = try HostFoldersTests.id(l, "one.txt")
        var n: UInt32 = 1
        for (allowed, locked, status, why) in [(false, false, FileStatus.declined, HostFileWindow.off), (true, true, FileStatus.later, HostFileWindow.locked), (false, true, FileStatus.declined, HostFileWindow.off)] {
            r.allowed.with { $0 = allowed }; r.locked.with { $0 = locked }
            let a = try await r.listing(n, dir)
            #expect(a.status == status && a.detail == why && a.entries.isEmpty)
            r.window.handle(.get(request: n + 1, ids: [one]))
            r.window.handle(.new(request: n + 2, folder: dir, name: "New"))
            for i in [n + 1, n + 2] { let a = try await r.result(i); #expect(a.status == status && a.detail == why && a.id == 0) }
            r.line.viewer.send([r.files.url("from/first.bin")], into: { [window = r.window, n] id in window.handle(.put(request: n + 3, folder: dir, transfer: id)) })
            let p = try await r.result(n + 3)
            #expect(p.status == status && p.detail == why)
            try await r.files.says("refused") { if case .failed = $0 { true } else { false } }
            n += 4
        }
        #expect(r.files.names("home/In").isEmpty && r.files.names("host").isEmpty && r.looks.now == 1)
        await r.end()
    }

    /// The switch goes off, or the Mac is locked, while a large folder is on its way.
    @Test(arguments: [true, false]) func aListingEndsWithTheSwitchAndTheLock(lock: Bool) async throws {
        let r = try Rig()
        for i in 0 ..< HostFolders.partEntries * 2 + 5 { try Data().write(to: r.files.url("home/In/\(i)")) }
        let dir = try HostFoldersTests.id(try await r.home(), "In")
        r.holds.with { $0 = true }
        r.window.handle(.open(request: 5, folder: dir, flags: 0))
        try await FilesGoOnTests.eventually("the first part") { r.held.now.count == 1 }
        if lock { r.locked.with { $0 = true } } else { r.allowed.with { $0 = false } }
        r.held.with { let all = $0; $0 = []; all.forEach { $0() } }
        let parts = { r.said.now.filter { if case .listing(5, _, _, _, _) = $0 { true } else { false } } }
        try await FilesGoOnTests.eventually("the end") { parts().count == 2 }
        #expect(parts().last == .listing(request: 5, status: lock ? FileStatus.later : FileStatus.declined, detail: lock ? HostFileWindow.locked : HostFileWindow.off, more: false, entries: []))
        await r.end()
    }

    /// A new question ends the one before it, which says nothing more.
    @Test func anotherFolderEndsAListing() async throws {
        let r = try Rig()
        for i in 0 ..< HostFolders.partEntries + 5 { try Data().write(to: r.files.url("home/In/\(i)")) }
        let l = try await r.home(), dir = try HostFoldersTests.id(l, "In")
        r.holds.with { $0 = true }
        r.window.handle(.open(request: 5, folder: dir, flags: 0))
        try await FilesGoOnTests.eventually("the first part") { r.held.now.count == 1 }
        r.holds.with { $0 = false }
        #expect(try await r.listing(6, FolderMessage.start).entries.count == 1)
        #expect(!r.said.now.contains { if case .listing(5, _, _, false, _) = $0 { true } else { false } })
        await r.end()
    }

    @Test func filesGoOverByNumber() async throws {
        let r = try Rig(), l = try await r.home(), saved = Box([[URL]?]())
        r.line.viewer.want(1, into: r.files.url("chosen"), only: .init([("one.txt", false)])) { u in saved.with { $0.append(u) } }
        r.window.handle(.get(request: 1, ids: [try HostFoldersTests.id(l, "one.txt")]))
        #expect(try await r.result(1).status == FileStatus.ok)
        try await FilesGoOnTests.eventually("it arrives") { saved.now.count == 1 }
        #expect(r.files.names("chosen") == ["one.txt"] && r.files.names("viewer").isEmpty)

        let dir = try HostFoldersTests.id(l, "In")
        r.window.handle(.new(request: 2, folder: dir, name: "New"))
        let new = try await r.result(2)
        #expect(new.status == FileStatus.ok)
        r.line.viewer.send(r.files.files, into: { [window = r.window] id in window.handle(.put(request: 3, folder: new.id, transfer: id)) })
        #expect(try await r.result(3).status == FileStatus.ok)
        try await r.files.says("sent") { if case .sent(3, _) = $0 { true } else { false } }
        #expect(r.files.arrived("home/In/New") && r.files.names("host").isEmpty)

        // A number that nobody gave out: the files go nowhere, not to the usual folder either.
        r.line.viewer.send([r.files.url("from/first.bin")], into: { [window = r.window] id in window.handle(.put(request: 4, folder: 4_000_000, transfer: id)) })
        #expect(try await r.result(4).status == FileStatus.nothing)
        try await r.files.says("refused") { if case .failed = $0 { true } else { false } }
        #expect(r.files.names("host").isEmpty)
        await r.end()
    }

    @Test func whatTheSessionMayNotDo() async throws {
        let r = try Rig(get: false, put: false), l = try await r.home()
        let dir = try HostFoldersTests.id(l, "In"), one = try HostFoldersTests.id(l, "one.txt")
        r.window.handle(.get(request: 1, ids: [one]))
        r.window.handle(.new(request: 2, folder: dir, name: "New"))
        r.line.viewer.send([r.files.url("from/first.bin")], into: { [window = r.window] id in window.handle(.put(request: 3, folder: dir, transfer: id)) })
        for i in 1 ... 3 as ClosedRange<UInt32> { #expect(try await r.result(i).status == FileStatus.declined, "\(i)") }
        #expect(r.files.names("home/In").isEmpty)
        await r.end()
    }
}

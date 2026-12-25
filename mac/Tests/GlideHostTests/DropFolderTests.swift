import Foundation
@testable import GlideCore
import Testing

/// Dropped files that aren't on this Mac's disk.
@Suite struct DropFolderTests {
    private static func there(_ u: URL) -> Bool { FileManager.default.fileExists(atPath: u.path) }

    private static func base() -> URL { FileManager.default.temporaryDirectory.appendingPathComponent("glide-drops-test-\(UUID().uuidString)") }

    @Test func itGoesWhenNobodyNeedsIt() throws {
        let base = Self.base()
        defer { try? FileManager.default.removeItem(at: base) }
        var f: DropFolder? = try DropFolder(in: base)
        let dir = f!.url
        try Data("a".utf8).write(to: f!.part(0).appendingPathComponent("a"))
        #expect(try FileManager.default.attributesOfItem(atPath: dir.path)[.posixPermissions] as? Int == 0o700)
        f = nil
        #expect(try FileManager.default.contentsOfDirectory(atPath: base.path).isEmpty)
    }

    @Test func whatWasLeftIsDeletedAndWhatIsInUseIsNot() throws {
        let base = Self.base()
        defer { try? FileManager.default.removeItem(at: base) }
        let used = try DropFolder(in: base)
        let left = UUID().uuidString, noLock = UUID().uuidString
        for d in [left, noLock, "mine"] { try FileManager.default.createDirectory(at: base.appendingPathComponent("\(d)/deep"), withIntermediateDirectories: true) }
        for d in [left, "mine"] { try Data().write(to: base.appendingPathComponent("\(d).lock")) }
        let link = base.appendingPathExtension("link")
        defer { try? FileManager.default.removeItem(at: link) }
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: base)
        DropFolder.clean(link)
        #expect(Self.there(base.appendingPathComponent(left)), "nothing is deleted through a link")
        #expect(throws: FileFailure.self) { try DropFolder(in: link) }
        DropFolder.clean(base)
        let names = try FileManager.default.contentsOfDirectory(atPath: base.path)
        #expect(Set(names) == [used.url.lastPathComponent, used.url.lastPathComponent + ".lock", noLock, "mine", "mine.lock"])
        withExtendedLifetime(used) {}
    }

    @Test func countsWhatWasPromised() {
        let u = { (path: String) in URL(fileURLWithPath: "/drop/\(path)") }
        var p = PromisedFiles(sources: 2)
        p.arrived(0, u("0/a"), error: nil)  // before it said how many
        #expect(!p.complete)
        p.asked(0, files: 2)
        p.asked(1, files: 0)
        p.arrived(1, u("1/a"), error: nil)
        #expect(!p.complete)
        p.arrived(0, u("0/b"), error: nil)
        #expect(p.complete && p.failure == nil && p.urls == [u("0/a"), u("1/a"), u("0/b")])

        p = PromisedFiles(sources: 2)
        p.asked(0, files: 1)
        p.arrived(0, u("0/a"), error: "no space")
        #expect(p.complete && p.failure == "no space", "nothing is sent, so nothing is waited for")
    }

    /// Until the transfer is over, also if the connection breaks meanwhile.
    @Test(arguments: [true, false]) func itStaysUntilTheFilesAreSent(offered: Bool) async throws {
        let r = try FilesGoOnTests.Rig()
        var f: DropFolder? = try DropFolder(in: r.url("drops"))
        let dir = f!.url
        for name in ["first.bin", "folder"] { try FileManager.default.copyItem(at: r.url("from/\(name)"), to: dir.appendingPathComponent(name)) }
        var s = r.connect(offered ? .after(400_000) : .never)
        if !offered { s.down.with { $0 = true } }  // the offer is lost
        s.viewer.send(["first.bin", "folder"].map { dir.appendingPathComponent($0) }, held: f)
        f = nil
        try await r.lose(s)
        #expect(Self.there(dir))
        s = r.connect(.never)
        try await r.done(true)
        try await FilesGoOnTests.eventually("everything is there") { r.arrived("host") }
        try await FilesGoOnTests.eventually("the folder is gone") { !Self.there(dir) }
        await r.hangUp(s, lost: false)
    }

    @Test func itGoesWhenTheTransferIsCancelled() async throws {
        let r = try FilesGoOnTests.Rig()
        var f: DropFolder? = try DropFolder(in: r.url("drops"))
        let dir = f!.url
        try FilesGoOnTests.data(FilesGoOnTests.big, 2).write(to: dir.appendingPathComponent("big"))
        let s = r.connect(.after(400_000))
        s.viewer.send([dir.appendingPathComponent("big")], held: f)
        f = nil
        try await r.lose(s)
        #expect(Self.there(dir))
        r.window.forget()
        try await FilesGoOnTests.eventually("the folder is gone") { !Self.there(dir) }
    }
}

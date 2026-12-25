import CryptoKit
import Foundation
import Testing
@testable import GlideCore

/// What a crash leaves in the folders that files went into.
@Suite final class UnfinishedTests {
    private let dir: URL
    private var lists: URL { dir.appendingPathComponent("unfinished") }

    init() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-unfinished-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir.appendingPathComponent("unfinished"), withIntermediateDirectories: true)
    }

    deinit { try? FileManager.default.removeItem(at: dir) }

    private func half(_ folder: String, tag: UInt32) throws -> URL {
        let s = dir.appendingPathComponent(folder).appendingPathComponent(FileIncoming.stagingName)
        try FileManager.default.createDirectory(at: s, withIntermediateDirectories: true)
        let u = s.appendingPathComponent(String(format: ".glide-00000001-0-%08x00000000.tmp", tag))
        try Data("half".utf8).write(to: u)
        return u
    }

    private func crashed(_ name: String, tag: UInt32, _ folders: [String]) throws {
        let l = Unfinished.List(tag: tag, folders: folders.map { dir.appendingPathComponent($0).path })
        try JSONEncoder().encode(l).write(to: lists.appendingPathComponent(name))
    }

    private var left: [String] { ((try? FileManager.default.contentsOfDirectory(atPath: lists.path)) ?? []).filter { $0 != "lock" }.sorted() }
    private func there(_ u: URL) -> Bool { FileManager.default.fileExists(atPath: u.path) }

    @Test func whatACrashLeftGoesAtTheNextStart() async throws {
        // This process runs, and one that crashed used the same folder and another one.
        let mine = try half("a", tag: 7), theirs = try half("a", tag: 8), other = try half("b", tag: 8)
        let u = Unfinished(tag: 7)
        // `start` clears in the background, whenever that gets its turn. Only once that is over are there lists that this
        // test clears: the other run would hold some of them, as a process that runs does.
        try crashed("0-before.json", tag: 9, [])
        u.start(own: dir)
        for _ in 0..<24_000 where !left.isEmpty { try await Task.sleep(nanoseconds: 5_000_000) }
        try #require(left.isEmpty, "the start clears too")
        u.begin(dir.appendingPathComponent("a").path)
        #expect(left.count == 1)
        try crashed("1-crashed.json", tag: 8, ["a", "b"])
        try crashed("2-unplugged.json", tag: 8, ["not there", "b"])
        try Data("{\"tag\":".utf8).write(to: lists.appendingPathComponent("3-cut.json"))
        Unfinished.clear(lists)
        #expect(there(mine) && !there(theirs) && !there(other))
        #expect(!there(dir.appendingPathComponent("b").appendingPathComponent(FileIncoming.stagingName)), "it was empty")
        #expect(left.count == 2 && left.contains("2-unplugged.json"), "this process's, and the one with a folder that may come back: \(left)")
        Unfinished.clear(lists, now: Date().addingTimeInterval(Unfinished.forgetAfter + 60))
        #expect(left.count == 1)

        // A second transfer into the same folder, then both are over.
        u.begin(dir.appendingPathComponent("a").path)
        u.end(dir.appendingPathComponent("a").path)
        #expect(left.count == 1)
        u.end(dir.appendingPathComponent("a").path)
        #expect(left.isEmpty, "nothing says where files went once they are there")
    }

    @Test func partialFilesSayWhoseTheyAre() {
        #expect(FileIncoming.tag(ofTemp: ".glide-00000001-0-0000000700000001.tmp") == 7)
        #expect(FileIncoming.tag(ofTemp: ".glide-00000001-0-0000000700000001.part") == 7, "as Glide 0.9.8 named them")
        #expect(FileIncoming.tag(ofTemp: ".glide-00000001-0.part") == nil)
        #expect(FileIncoming.tag(ofTemp: "a-b-c-0000000700000001.tmp") == nil)
    }

    /// Two files, one after the other: the folder stays for both, and goes with the last.
    @Test func theHiddenFolderStaysForTheWholeTransfer() throws {
        let root = dir.appendingPathComponent("in"), staging = root.appendingPathComponent(FileIncoming.stagingName)
        let files = ["1", "2", "3"].map { FileEntry(path: $0, size: 1, mtimeMs: 1) }
        let inc = try FileIncoming(id: 1, root: root, entries: files, rel: [["1"], ["2"], ["3"]])
        let one = Data("x".utf8), hash = Data(SHA256.hash(data: one))
        try inc.chunk(index: 0, offset: 0, data: one)
        try inc.end(index: 0, sha256: hash)
        #expect(there(staging))
        // Somebody tidies up in between.
        try FileManager.default.removeItem(at: staging)
        try inc.chunk(index: 1, offset: 0, data: one)
        try inc.end(index: 1, sha256: hash)
        try inc.chunk(index: 2, offset: 0, data: one)
        try inc.end(index: 2, sha256: hash)
        #expect(!there(staging) && inc.allDone)
        #expect(try FileManager.default.contentsOfDirectory(atPath: root.path).sorted() == ["1", "2", "3"])
    }
}

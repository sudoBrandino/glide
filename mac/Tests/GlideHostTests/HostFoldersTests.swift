import Foundation
@testable import GlideCore
import Testing

/// What a viewer may see of this Mac's folders (PROTOCOL.md §15.2, §15.3). The same cases as `folders_tests.rs`.
@Suite struct HostFoldersTests {
    /// Its real path, and gone at the end.
    final class Temp {
        let dir: URL
        init() throws {
            let d = FileManager.default.temporaryDirectory.appendingPathComponent("glide-folders-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
            guard let p = realpath(d.path, nil) else { throw CocoaError(.fileNoSuchFile) }
            defer { free(p) }
            dir = URL(fileURLWithPath: String(cString: p), isDirectory: true)
        }
        deinit { try? FileManager.default.removeItem(at: dir) }

        func at(_ p: String) -> URL { dir.appendingPathComponent(p) }
        func path(_ p: String) -> String { at(p).path }
        func folder(_ p: String...) throws { for p in p { try FileManager.default.createDirectory(at: at(p), withIntermediateDirectories: true) } }
        func file(_ p: String, _ text: String = "x") throws { try Data(text.utf8).write(to: at(p)) }
        func link(_ p: String, to: String) throws { try FileManager.default.createSymbolicLink(atPath: path(p), withDestinationPath: to) }
        func move(_ p: String, _ to: String) throws { try FileManager.default.moveItem(at: at(p), to: at(to)) }
        func remove(_ p: String) throws { try FileManager.default.removeItem(at: at(p)) }
        func there(_ p: String) -> Bool { FileManager.default.fileExists(atPath: path(p)) }
    }

    static func folders(_ starts: [URL], own: [URL] = [], closed: [URL] = []) -> HostFolders {
        HostFolders(.init(starts: starts.map { ("start " + $0.lastPathComponent, $0) }, own: own, closed: closed))
    }

    /// All parts of a listing, sorted by name, and its status.
    static func all(_ f: HostFolders, _ id: UInt32, _ flags: UInt8 = 0) -> (status: UInt8, entries: [FolderEntry]) {
        var got: [FolderEntry] = []
        guard let (s, last) = f.list(id, flags: flags, part: { got += $0; return true }) else { return (FileStatus.io, []) }
        return (s, (got + last).sorted { Data($0.name.utf8).lexicographicallyPrecedes(Data($1.name.utf8)) })
    }

    static func names(_ l: [FolderEntry]) -> [String] { l.map(\.name) }
    static func id(_ l: [FolderEntry], _ name: String) throws -> UInt32 { try #require(l.first { $0.name == name }, "no \(name) in \(names(l))").id }
    static func first(_ f: HostFolders) throws -> UInt32 { try #require(all(f, FolderMessage.start).entries.first).id }

    /// The status with which it is refused, 0 if it isn't.
    static func refused(_ f: () throws -> Void) -> UInt8 {
        do { try f(); return 0 } catch { return (error as? HostFolders.Refused)?.status ?? 255 }
    }

    /// Opens a file as a sender does, and asks.
    static func may(_ may: (Int32) -> Bool, _ path: String) -> Bool {
        let fd = open(path, O_RDONLY)
        defer { close(fd) }
        return fd >= 0 && may(fd)
    }

    private typealias T = HostFoldersTests

    /// What other apps keep for themselves: there, but never opened.
    @Test func aClosedFolder() throws {
        let t = try Temp()
        try t.folder("home/Library/Containers/app", "home/Library/Fonts")
        try t.file("home/Library/Containers/app/secret")
        try t.file("home/Library/Fonts/a.ttf")
        try t.link("home/way", to: t.path("home/Library/Containers"))
        try t.link("home/deep", to: t.path("home/Library/Containers/app"))
        let f = T.folders([t.at("home")], closed: [t.at("home/Library/Containers"), t.at("home/Library/Group Containers")])
        let home = T.all(f, try T.first(f)).entries
        #expect(home.map(\.kind) == [.folder, .other, .other], "\(home)")
        let library = T.all(f, try T.id(home, "Library")).entries
        #expect(library.map(\.name) == ["Containers", "Fonts"] && library.map(\.kind) == [.other, .folder])
        let id = try T.id(library, "Containers")
        #expect(T.all(f, id).status == FileStatus.noAccess && T.refused { _ = try f.picked([id]) } == FileStatus.noAccess)
        #expect(T.refused { _ = try f.newFolder(in: id, "x") } == FileStatus.noAccess)
        // The folder that it is in is sent without it.
        let c = try FileCollector.collect(f.picked([try T.id(home, "Library")]), limits: FileLimits(), enter: f.mayEnter()).get()
        #expect(c.files.map(\.entry.path) == ["Library/Fonts/a.ttf"] && c.skipped == ["Library/Containers (not available)"])
    }

    @Test func aFolderAndWhatIsInIt() throws {
        let t = try Temp()
        try t.folder("home/Photos/2024")
        try t.file("home/a ü.txt", "hello")
        try t.file("home/Photos/b.jpg", "12")
        let f = T.folders([t.at("home"), t.at("not there")])
        let starts = T.all(f, FolderMessage.start)
        #expect(starts.status == 0 && T.names(starts.entries) == ["start home"] && starts.entries[0].kind == .start)
        let home = starts.entries[0].id, l = T.all(f, home).entries
        #expect(T.names(l) == ["Photos", "a ü.txt"])
        #expect(l.map(\.kind) == [.folder, .file] && l.map(\.size) == [0, 5] && l[1].mtimeMs > 1_600_000_000_000)
        let l2 = T.all(f, try T.id(l, "Photos")).entries
        #expect(T.names(l2) == ["2024", "b.jpg"])
        #expect(T.all(f, try T.id(l2, "2024")) == (0, []))
        // The numbers from before still count, and a file isn't a folder.
        #expect(T.all(f, home).status == 0 && T.all(f, l[1].id) == (FileStatus.nothing, []))
        let p = try f.picked([l[1].id, T.id(l2, "2024")])
        #expect(p.map(\.name) == ["a ü.txt", "2024"] && p.map(\.url.hasDirectoryPath) == [false, true])
        // Numbers that nobody gave out.
        for n in [9999, UInt32.max] {
            #expect(T.all(f, n).status == FileStatus.nothing && T.refused { _ = try f.picked([n]) } == FileStatus.nothing)
        }
        #expect(T.refused { _ = try T.folders([t.at("home")]).folder(1) } == FileStatus.nothing, "another connection's numbers")
    }

    @Test func whatIsGoneOrReplacedIsNotUsed() throws {
        let t = try Temp()
        try t.folder("home/d/e")
        try t.file("home/f"); try t.file("home/g")
        let f = T.folders([t.at("home")]), l = T.all(f, try T.first(f)).entries
        try t.remove("home/f"); try t.folder("home/f")
        try t.remove("home/g")
        try t.remove("home/d"); try t.file("home/d")
        for n in ["f", "g", "d"] {
            let i = try T.id(l, n)
            #expect(T.refused { _ = try f.picked([i]) } == FileStatus.nothing, "\(n)")
        }
    }

    @Test func theOldestNumbersGoFirst() throws {
        let t = try Temp()
        for i in 10 ..< 40 { try t.file("\(i)") }
        let f = T.folders([t.dir])
        f.idsMax = 65
        let start = try T.first(f)
        let lists = try (0 ..< 3).map { _ in T.all(f, try T.first(f)).entries }
        #expect(T.refused { _ = try f.picked([lists[0][0].id]) } == FileStatus.nothing)
        #expect(T.refused { _ = try f.folder(start) } == FileStatus.nothing)
        for l in lists[1...] { #expect(try f.picked([l[0].id, l[29].id]).count == 2) }
        f.listedMax = 12
        let l = T.all(f, try T.first(f))
        #expect(l.status == FileStatus.tooLarge && l.entries.count == 12)
        #expect(try f.picked([l.entries[11].id]).count == 1)
    }

    @Test func aBigFolderComesInPartsAndCanBeStopped() throws {
        let t = try Temp()
        for i in 0 ..< HostFolders.partEntries + 5 { try t.file("\(i)", "") }
        let f = T.folders([t.dir]), s = try T.first(f)
        var parts: [[FolderEntry]] = []
        let last = try #require(f.list(s, flags: 0) { parts.append($0); return true })
        #expect(last.status == 0 && parts.map(\.count) == [HostFolders.partEntries] && last.entries.count == 5)
        #expect(Set((parts[0] + last.entries).map(\.id)).count == HostFolders.partEntries + 5)
        #expect(try f.picked([last.entries[4].id, parts[0][0].id]).count == 2)
        #expect(f.list(s, flags: 0) { _ in false } == nil)
    }

    @Test func aNewFolder() throws {
        let t = try Temp(), f = T.folders([t.dir]), s = try T.first(f)
        for (name, got) in [("New", "New"), ("New", "New (2)"), ("../x", ".._x")] {
            let o = try f.folder(f.newFolder(in: s, name))
            #expect(o.real == t.path(got), "\(name)")
        }
        for bad in ["", "..", "."] { #expect(T.refused { _ = try f.newFolder(in: s, bad) } == FileStatus.badName, "\(bad)") }
        #expect(T.refused { _ = try f.newFolder(in: 9999, "x") } == FileStatus.nothing)
    }

    @Test func glidesOwnFoldersAreNeverShown() throws {
        let t = try Temp()
        try t.folder("home/conf/glide-own/keys", "home/conf/other")
        try t.file("home/conf/glide-own/host.json")
        let f = T.folders([t.at("home"), t.at("home/conf/glide-own")], own: [t.at("home/conf/glide-own")])
        let starts = T.all(f, FolderMessage.start).entries
        #expect(T.names(starts) == ["start home"])
        let l = T.all(f, starts[0].id).entries
        #expect(T.names(T.all(f, try T.id(l, "conf"), FolderMessage.hidden).entries) == ["other"])
        let enter = f.mayEnter(), send = f.maySend()
        #expect(enter(t.at("home/conf")) && enter(t.at("home/conf/other")))
        #expect(!enter(t.at("home/conf/glide-own")) && !enter(t.at("home/conf/glide-own/keys")) && !enter(t.dir))
        #expect(!T.may(send, t.path("home/conf/glide-own/host.json")))
    }

    /// The folder in a snapshot, on a backup disk or of another account has other numbers, but the same keys.
    @Test func aGlideFolderWithKeysIsNeverShown() throws {
        let t = try Temp()
        let some = [("snap/Glide", "host-key"), ("pc/glide", "host-identity.key"), ("mine/glide", "main.swift"), ("keys", "host-key")]
        for (d, n) in some { try t.folder(d + "/logs"); try t.file(d + "/" + n) }
        let f = T.folders([t.dir, t.at("snap/Glide")]), starts = T.all(f, FolderMessage.start).entries
        #expect(starts.count == 1)
        let l = T.all(f, starts[0].id).entries
        for (n, shown) in [("snap", []), ("pc", []), ("mine", ["glide"]), ("keys", ["host-key", "logs"])] {
            #expect(T.names(T.all(f, try T.id(l, n)).entries) == shown, "\(n)")
        }
        let enter = f.mayEnter(), send = f.maySend()
        #expect(!enter(t.at("snap/Glide")) && !enter(t.at("pc/glide/logs")) && enter(t.at("mine/glide/logs")))
        #expect(!T.may(send, t.path("snap/Glide/host-key")) && T.may(send, t.path("keys/host-key")))
    }

    @Test func signingKeyBackupsAndInterruptedWritesArePrivate() throws {
        let hash = String(repeating: "a", count: 64)
        for name in ["glide-mldsa65-host-\(hash).key", "glide-mldsa65-viewer-\(hash).dpapi.bak",
                     "GLIDE-MLDSA65-host-\(hash).dpapi.123.tmp", ".glide-mldsa65-viewer-\(hash).key.ABC123"] {
            let t = try Temp()
            try t.folder("Glide")
            try t.file("Glide/" + name)
            try t.file(name)
            let f = T.folders([t.dir]), first = try T.first(f)
            #expect(T.all(f, first, FolderMessage.hidden).entries.isEmpty)
            #expect(!f.mayEnter()(t.at("Glide")))
            #expect(!T.may(f.maySend(), t.path(name)))
        }
    }

    @Test func signingKeyScanIsReusedOnlyWithinOneTransfer() throws {
        let t = try Temp(), key = "Glide/glide-mldsa65-host-" + String(repeating: "a", count: 64) + ".key"
        try t.folder("Glide")
        try t.file("Glide/download")
        let f = T.folders([t.dir]), may = f.maySend()
        #expect(T.may(may, t.path("Glide/download")))
        try t.file(key)
        #expect(T.may(may, t.path("Glide/download")))
        #expect(!T.may(may, t.path(key)))
        #expect(!T.may(f.maySend(), t.path("Glide/download")))
    }

    @Test func glidesOwnThingsHaveNoSecondPath() throws {
        let t = try Temp()
        try t.folder("home/conf/own")
        try t.file("home/conf/own/secret"); try t.file("home/a")
        #expect(link(t.path("home/conf/own/secret"), t.path("home/b")) == 0)
        let places = HostFolders.Places(starts: [("home", t.at("home"))], own: [t.at("home/conf/own")]), f = HostFolders(places)
        #expect(T.names(T.all(f, try T.first(f)).entries) == ["a", "conf"])
        #expect(T.may(f.maySend(), t.path("home/a")) && !T.may(f.maySend(), t.path("home/b")))
        // What is in such a folder, whatever its path says.
        var look = HostFolders.Look(places)
        try t.folder("home/conf/own/sub")
        try t.file("home/conf/own/sub/deep")
        look.own = []
        func may(_ p: String) -> Bool {
            var st = stat()
            return lstat(t.path(p), &st) == 0 && look.may(st, t.path(p))
        }
        for p in ["", "/secret", "/sub", "/sub/deep"] { #expect(look.allowed(t.path("home/conf/own" + p)) && !may("home/conf/own" + p), "\(p)") }
        #expect(may("home/a") && may("home/conf"))
    }

    @Test func anOpenFolderStaysTheSameOne() throws {
        let t = try Temp()
        try t.folder("home/In", "out")
        let f = T.folders([t.at("home")]), l = T.all(f, try T.first(f)).entries, o = try f.folder(T.id(l, "In"))
        try t.move("home/In", "home/Moved")
        try t.link("home/In", to: t.path("out"))
        try Data("x".utf8).write(to: URL(fileURLWithPath: o.path).appendingPathComponent("a.txt"))
        #expect(t.there("home/Moved/a.txt") && !t.there("out/a.txt"))
    }

    @Test func linksLeadOnlyToWhatMayBeSeen() throws {
        let t = try Temp()
        try t.folder("home/docs/deep", "home/.own", "outside")
        try t.file("home/docs/a", "123"); try t.file("home/.own/key"); try t.file("outside/secret")
        for (to, at) in [("docs", "to docs"), ("docs/a", "to a"), ("../outside", "out"), (".own", "own"), (".own/key", "own key"), ("nowhere", "broken"), ("loop", "loop"),
                         ("to docs/deep/../a", "around"), ("../outside/../home/docs", "back")] { try t.link("home/" + at, to: to) }
        let f = T.folders([t.at("home")], own: [t.at("home/.own")]), l = T.all(f, try T.first(f), FolderMessage.hidden).entries
        #expect(!T.names(l).contains(".own"))
        for (n, k) in [("to docs", .linkToFolder), ("back", .linkToFolder), ("to a", .linkToFile), ("around", .linkToFile), ("out", .other), ("own", .other),
                       ("own key", .other), ("broken", .other), ("loop", .other)] as [(String, FolderEntry.Kind)] {
            let e = try #require(l.first { $0.name == n })
            #expect(e.kind == k && (T.refused { _ = try f.picked([e.id]) } == 0) == (k != .other), "\(n)")
        }
        #expect(l.first { $0.name == "to a" }?.size == 3)
        let p = try f.picked([T.id(l, "to a")])[0]
        #expect(p.url.lastPathComponent == "a" && p.name == "to a", "what it leads to, under its own name")
        #expect(T.names(T.all(f, try T.id(l, "to docs")).entries) == ["a", "deep"])

        // A link that leads elsewhere now, a folder that became a link, and one on the way that did.
        try t.remove("home/to docs"); try t.link("home/to docs", to: "../outside")
        #expect(T.all(f, try T.id(l, "to docs")) == (FileStatus.noAccess, []))
        let d = T.all(f, try T.id(l, "docs")).entries
        try t.move("home/docs", "home/docs2"); try t.link("home/docs", to: "../outside"); try t.file("outside/a")
        #expect(T.all(f, try T.id(l, "docs")) == (FileStatus.nothing, []))
        let a = try T.id(d, "a")
        #expect(T.refused { _ = try f.picked([a]) } == FileStatus.noAccess)
        #expect(!f.mayEnter()(t.at("home/docs")) && !T.may(f.maySend(), t.path("home/docs/a")))
    }

    @Test func oddThingsAreShownAndNeverOpened() throws {
        let t = try Temp()
        try t.file(".hidden"); try t.folder("closed")
        #expect(mkfifo(t.path("pipe"), 0o600) == 0 && chmod(t.path("closed"), 0) == 0)
        defer { chmod(t.path("closed"), 0o700) }
        let f = T.folders([t.dir]), l = T.all(f, try T.first(f)).entries
        #expect(T.names(l) == ["closed", "pipe"] && l[1].kind == .other)
        #expect(T.refused { _ = try f.picked([l[1].id]) } == FileStatus.noAccess)
        if getuid() != 0 { #expect(T.all(f, l[0].id) == (FileStatus.noAccess, [])) }
        #expect(T.names(T.all(f, try T.first(f), FolderMessage.hidden).entries) == [".hidden", "closed", "pipe"])
    }

    @Test func pathsAreComparedByTheirParts() {
        for (p, of, inside) in [("/a/b", "/a", true), ("/a", "/a", true), ("/ab", "/a", false), ("/A/b", "/a", true), ("/", "/a", false), ("/a", "/", true)] {
            #expect(HostFolders.inside(p, of) == inside, "\(p) in \(of)")
        }
        // A name can start with a mark that would join the slash.
        #expect(HostFolders.parts("/a/\u{301}b") == ["a", "\u{301}b"])
    }
}

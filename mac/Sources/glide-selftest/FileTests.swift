import CryptoKit
import Darwin
import Foundation
import GlideCore

// File transfer (PROTOCOL.md §6): shared vectors (docs/file-transfer-vectors.json), receiver
// safety (no overwrite, verification, quarantine), sender walk, and an engine loopback.

struct FileVectors: Decodable {
    struct Msg: Decodable { let name: String; let hex: String }
    struct PathV: Decodable { let `in`: String; let out: [String]? }
    struct Suffix: Decodable { let name: String; let n: Int; let dir: Bool; let out: String }
    let messages: [Msg]
    let paths: [PathV]
    let suffix: [Suffix]
}

func tempDir(_ tag: String) -> URL {
    let d = FileManager.default.temporaryDirectory.appendingPathComponent("glide-selftest-\(tag)-\(getpid())-\(UInt32.random(in: 0...UInt32.max))")
    try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
    return d
}

func listAll(_ d: URL) -> [String] {
    (FileManager.default.enumerator(atPath: d.path)?.allObjects as? [String] ?? []).sorted()
}

func pseudoRandom(_ n: Int, seed: UInt32) -> Data {
    var x = seed
    var d = Data(count: n)
    d.withUnsafeMutableBytes { (p: UnsafeMutableRawBufferPointer) in
        for i in 0..<n { x ^= x << 13; x ^= x >> 17; x ^= x << 5; p[i] = UInt8(truncatingIfNeeded: x) }
    }
    return d
}

func fileTests(vectorsDir: URL) throws {
    let v = try JSONDecoder().decode(FileVectors.self, from: Data(contentsOf: vectorsDir.appendingPathComponent("file-transfer-vectors.json")))

    // Messages: reference bytes, both message enums.
    let sha = Data(SHA256.hash(data: Data("hello".utf8)))
    let cases: [String: FileMessage] = [
        "FileCaps": .caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000),
        "FileOffer": .offer(id: 1, totalBytes: 5, files: [FileEntry(path: "Photos/a.jpg", size: 5, mtimeMs: 1_700_000_000_123), FileEntry(path: "b.txt", size: 0, mtimeMs: -1)]),
        "FileAnswer": .answer(id: 1, status: 0, detail: ""),
        "FileAnswerDecline": .answer(id: 0x8000_0002, status: 2, detail: "max 1 GiB"),
        "FileChunk": .chunk(id: 1, index: 0, offset: 0, data: Data("hello".utf8)),
        "FileEnd": .end(id: 1, index: 0, sha256: sha),
        "FileAck": .ack(id: 1, bytes: 5),
        "FileCancel": .cancel(id: 0x8000_0001, reason: 7, detail: "user"),
        "FileDone": .done(id: 1, files: 2),
        "FilePull": .pull,
        "FilePullResult": .pullResult(status: 11, detail: "no files"),
        "FileCapsClip": .caps(flags: FileMessage.capsReceive | FileMessage.capsSend | FileMessage.capsClip, maxTotalBytes: 8 << 30, maxFiles: 10000),
        "FileClip": .clip(clip: 7, items: 2),
        "FileClipGone": .clip(clip: 8, items: 0),
        "FileClipList": .clipList(clip: 7),
        "FileClipListing": .clipListing(clip: 7, status: 0, detail: "skipped 1 link", totalBytes: 5,
                                        files: [FileEntry(path: "Photos/a.jpg", size: 5, mtimeMs: 1_700_000_000_123), FileEntry(path: "b.txt", size: 0, mtimeMs: -1)]),
        "FileClipListingFailed": .clipListing(clip: 7, status: 11, detail: "gone", totalBytes: 0, files: []),
        "FileClipFetch": .clipFetch(id: 0xC000_0001, clip: 7, first: 1),
        "FileClipFetchFrom": .clipFetch(id: 0xC000_0002, clip: 7, first: 1, offset: 262_144),
        "FileCapsPasteResume": .caps(flags: 0x5F, maxTotalBytes: 8 << 30, maxFiles: 10000),
        "FileResumePaste": .resume(id: 0xC000_0007, offer: sha, index: 0, offset: 0),
        "FileResumeAtPaste": .resumeAt(id: 0xC000_0007, status: 11, detail: "", index: 0, offset: 0),
        "FileResume": .resume(id: 0x8000_0001, offer: sha, index: 1, offset: 262_144),
        "FileResumeAt": .resumeAt(id: 0x8000_0001, status: 0, detail: "", index: 1, offset: 262_144),
        "FileResumeAtLater": .resumeAt(id: 1, status: 12, detail: "locked", index: 0, offset: 0),
    ]
    let folders: [String: FolderMessage] = [
        "FolderOpenStart": .open(request: 1, folder: FolderMessage.start, flags: 0),
        "FolderOpenHidden": .open(request: 2, folder: 17, flags: FolderMessage.hidden),
        "FolderListing": .listing(request: 2, status: 0, detail: "", more: true, entries: [
            FolderEntry(id: 18, kind: .folder, size: 0, mtimeMs: 1_700_000_000_123, name: "Photos"),
            FolderEntry(id: 19, kind: .file, size: 5, mtimeMs: -1, name: "a \u{FC}.txt"),
            FolderEntry(id: 20, kind: .linkToFolder, size: 0, mtimeMs: 0, name: "l"),
            FolderEntry(id: 21, kind: .linkToFile, size: 9, mtimeMs: 0, name: "m"),
            FolderEntry(id: 22, kind: .other, size: 0, mtimeMs: 0, name: "pipe"),
            FolderEntry(id: 23, kind: .start, size: 0, mtimeMs: 0, name: "Documents"),
        ]),
        "FolderListingRefused": .listing(request: 3, status: FileStatus.noAccess, detail: "no access", more: false, entries: []),
        "FilesGet": .get(request: 4, ids: [18, 19]),
        "FilesResult": .result(request: 4, status: 0, detail: "", id: 0x8000_0002),
        "FilesResultRefused": .result(request: 0, status: FileStatus.declined, detail: "off", id: 0),
        "FilesPut": .put(request: 5, folder: 18, transfer: 3),
        "FolderNew": .new(request: 6, folder: 18, name: "New folder"),
    ]
    let hello = v.messages.filter { $0.name == "FilesHello" }.compactMap { Data(hex: $0.hex) }
    var same = hello.count == 1 && ClientMessage.filesHello(version: 2, flags: 0, name: "PC").encoded == hello[0]
    if same, case .filesHello(2, 0, "PC")? = try? ClientMessage.decode(hello[0]) {} else { same = false }
    check(same && (try? HostMessage.decode(hello[0])) == nil, "FilesHello matches reference bytes, and only a viewer sends it")
    check(cases.count + folders.count + 1 == v.messages.count, "file vectors: one case per reference message")
    for m in v.messages where folders[m.name] != nil {
        let want = Data(hex: m.hex) ?? Data(), msg = folders[m.name]!
        var ok = msg.encoded == want
        if case let .folder(d)? = try? ClientMessage.decode(want) { ok = ok && d == msg } else { ok = false }
        if case let .folder(d)? = try? HostMessage.decode(want) { ok = ok && d == msg } else { ok = false }
        for n in 1..<max(want.count, 1) where (try? HostMessage.decode(want.prefix(n))) != nil { ok = false }
        check(ok, "folder message \(m.name) matches reference bytes")
    }
    // A kind of a later version is shown and can't be used; a bogus count is refused without allocating.
    var later = ByteWriter(); later.u8(0xF1); later.u32(1); later.u8(0); later.str(""); later.u8(0); later.u16(1)
    let head = later.data
    later.u32(9); later.u8(200); later.u64(0); later.u64(0); later.str("n")
    if case let .folder(.listing(_, _, _, _, e))? = try? HostMessage.decode(later.data) { check(e.map(\.kind) == [.other], "a folder entry of an unknown kind") } else { check(false, "a folder entry of an unknown kind") }
    check((try? HostMessage.decode(head + Data(count: 22))) == nil && (try? ClientMessage.decode(Data([0xF2, 1, 0, 0, 0, 0xFF, 0xFF, 1, 0, 0, 0]))) == nil, "folder messages with a bogus count are rejected")
    for m in v.messages where folders[m.name] == nil && m.name != "FilesHello" {
        guard let want = Data(hex: m.hex), let msg = cases[m.name] else { check(false, "file vector \(m.name) known"); continue }
        var ok = msg.encoded == want && ClientMessage.file(msg).encoded == want && HostMessage.file(msg).encoded == want
        if case let .file(d)? = try? ClientMessage.decode(want) { ok = ok && d == msg } else { ok = false }
        if case let .file(d)? = try? HostMessage.decode(want) { ok = ok && d == msg } else { ok = false }
        // Truncations fail (a chunk's payload is open-ended, and a fetch without its offset is one from the start).
        for n in 1..<want.count where !(m.name == "FileChunk" && n >= 17) && !(m.name == "FileClipFetchFrom" && n == 13) {
            if (try? HostMessage.decode(want.prefix(n))) != nil { ok = false }
        }
        check(ok, "file message \(m.name) matches reference bytes")
    }
    // Huge declared count: rejected without allocating.
    var huge = ByteWriter(); huge.u8(0x71); huge.u32(1); huge.u64(0); huge.u32(UInt32.max)
    check((try? FileMessage.decode(huge.data)) == nil, "FileOffer with a bogus count is rejected")

    // Sanitizer vectors (shared with Rust and Python).
    var bad: [String] = []
    for p in v.paths {
        let got = try? FileNames.sanitizePath(p.in)
        let same = (got == nil && p.out == nil) || (got != nil && p.out != nil && got!.map { Array($0.utf8) } == p.out!.map { Array($0.utf8) })
        if !same { bad.append("\(p.in.prefix(40)) -> \(String(describing: got))") }
    }
    check(bad.isEmpty, "\(v.paths.count) path sanitizer vectors" + (bad.isEmpty ? "" : ": " + bad.joined(separator: "; ")))
    check(v.suffix.allSatisfy { FileNames.withSuffix($0.name, $0.n, isDir: $0.dir) == $0.out }, "collision suffix vectors")
    // A combining mark right after "/" must not hide the separator.
    check((try? FileNames.sanitizePath("a/\u{301}../x"))?.map { Array($0.utf8) } == [Array("a".utf8), Array("\u{301}".utf8), Array("x".utf8)], "separator followed by a combining mark")
    check((try? FileNames.sanitizePath("a/..\u{301}/x")) != nil && (try? FileNames.sanitizePath("../\u{301}")) == nil, "dot components compared as bytes")

    // Offer validation.
    let lim = FileLimits(maxTotalBytes: 100, maxFiles: 3)
    func st(_ r: Result<[[String]], FileFailure>) -> UInt8 { if case let .failure(f) = r { return f.status }; return 0 }
    let e = { (p: String, s: UInt64) in FileEntry(path: p, size: s, mtimeMs: 0) }
    check(st(FileOffers.validate(id: 1, total: 3, files: [e("a/b", 1), e("a/c", 2)], limits: lim, fromHost: false)) == 0, "offer: valid")
    check(st(FileOffers.validate(id: 0x8000_0001, total: 1, files: [e("a", 1)], limits: lim, fromHost: false)) == FileStatus.protocolError, "offer: host id from viewer")
    check(st(FileOffers.validate(id: 1, total: 9, files: [e("a", 1)], limits: lim, fromHost: false)) == FileStatus.protocolError, "offer: bad total")
    check(st(FileOffers.validate(id: 1, total: 0, files: [e("a", .max), e("b", 1)], limits: lim, fromHost: false)) == FileStatus.protocolError, "offer: size overflow")
    check(st(FileOffers.validate(id: 1, total: 101, files: [e("a", 101)], limits: lim, fromHost: false)) == FileStatus.tooLarge, "offer: too large")
    check(st(FileOffers.validate(id: 1, total: 0, files: (0..<4).map { e("f\($0)", 0) }, limits: lim, fromHost: false)) == FileStatus.tooLarge, "offer: too many files")
    check(st(FileOffers.validate(id: 1, total: 1, files: [e("../x", 1)], limits: lim, fromHost: false)) == FileStatus.badName, "offer: traversal refused")
    check(st(FileOffers.validate(id: 1, total: 2, files: [e("d", 1), e("D/x", 1)], limits: lim, fromHost: false)) == FileStatus.badName, "offer: file/folder clash")

    // Receiver: never overwrite, fresh top-level folder, quarantine, verification.
    let root = tempDir("in")
    defer { try? FileManager.default.removeItem(at: root) }
    try Data("existing".utf8).write(to: root.appendingPathComponent("a.txt"))
    try FileManager.default.createDirectory(at: root.appendingPathComponent("Photos"), withIntermediateDirectories: false)
    let files = [e("a.txt", 5), e("Photos/sub/x.jpg", 3), e("Photos/empty", 0)]
    let rel = try FileOffers.validate(id: 1, total: 8, files: files, limits: FileLimits(), fromHost: false).get()
    let inc = try FileIncoming(id: 1, root: root, entries: files, rel: rel)
    try inc.chunk(index: 0, offset: 0, data: Data("hel".utf8))
    check((try? inc.chunk(index: 0, offset: 1, data: Data("x".utf8))) == nil, "incoming: non-contiguous offset refused")
    try inc.chunk(index: 0, offset: 3, data: Data("lo".utf8))
    check((try? inc.chunk(index: 0, offset: 5, data: Data("!".utf8))) == nil, "incoming: data past the declared size refused")
    let a2 = try inc.end(index: 0, sha256: Data(SHA256.hash(data: Data("hello".utf8))))
    check(a2.lastPathComponent == "a (2).txt" && (try? String(contentsOf: root.appendingPathComponent("a.txt"), encoding: .utf8)) == "existing", "incoming: existing file not overwritten (a (2).txt)")
    check((try? inc.chunk(index: 2, offset: 0, data: Data("z".utf8))) == nil, "incoming: out-of-order file refused")
    try inc.chunk(index: 1, offset: 0, data: Data("jpg".utf8))
    try inc.end(index: 1, sha256: Data(SHA256.hash(data: Data("jpg".utf8))))
    try inc.end(index: 2, sha256: Data(SHA256.hash(data: Data())))
    check(inc.allDone && FileManager.default.fileExists(atPath: root.appendingPathComponent("Photos (2)/sub/x.jpg").path), "incoming: new top-level folder 'Photos (2)'")
    check(((try? FileManager.default.contentsOfDirectory(atPath: root.appendingPathComponent("Photos").path)) ?? ["x"]).isEmpty, "incoming: existing folder not merged into")
    let q = ["a (2).txt", "Photos (2)", "Photos (2)/sub", "Photos (2)/sub/x.jpg", "Photos (2)/empty"].allSatisfy { Quarantine.read(root.appendingPathComponent($0).path)?.hasPrefix("0081;") == true }
    check(q, "incoming: files and folders carry com.apple.quarantine")
    check(inc.saved.map(\.lastPathComponent) == ["a (2).txt", "Photos (2)"], "incoming: saved top-level items")
    check(!listAll(root).contains { $0.hasSuffix(".tmp") }, "incoming: no temp files left")
    check(!listAll(root).contains { $0.hasPrefix(FileIncoming.stagingName) }, "incoming: the staging folder is removed once empty")
    // Cut off mid-folder: the new folder is renamed "(incomplete)", never replacing anything;
    // a finished transfer keeps its names even if aborted afterwards.
    let rootCut = tempDir("incomplete")
    defer { try? FileManager.default.removeItem(at: rootCut) }
    try FileManager.default.createDirectory(at: rootCut.appendingPathComponent("Docs (incomplete)"), withIntermediateDirectories: false)
    let cut = [e("Fine/x", 1), e("Docs/a", 1), e("Docs/b", 1)]
    let incCut = try FileIncoming(id: 5, root: rootCut, entries: cut, rel: try FileOffers.validate(id: 5, total: 3, files: cut, limits: FileLimits(), fromHost: false).get())
    for (i, d) in ["x", "a"].enumerated() {
        try incCut.chunk(index: UInt32(i), offset: 0, data: Data(d.utf8))
        try incCut.end(index: UInt32(i), sha256: Data(SHA256.hash(data: Data(d.utf8))))
    }
    try incCut.chunk(index: 2, offset: 0, data: Data("b".utf8))
    incCut.abort()
    let moved = rootCut.appendingPathComponent("Docs (incomplete) (2)")
    check(!FileManager.default.fileExists(atPath: rootCut.appendingPathComponent("Docs").path)
          && (try? Data(contentsOf: moved.appendingPathComponent("a"))) == Data("a".utf8)
          && incCut.saved.map(\.lastPathComponent) == ["Fine", "Docs (incomplete) (2)"], "incoming: an interrupted folder is renamed '(incomplete)', a finished sibling isn't \(incCut.saved.map(\.lastPathComponent))")
    inc.abort()
    check(FileManager.default.fileExists(atPath: root.appendingPathComponent("Photos (2)").path), "incoming: a finished transfer keeps its folder name")

    // Bad SHA-256: nothing left behind.
    let root2 = tempDir("bad")
    defer { try? FileManager.default.removeItem(at: root2) }
    let inc2 = try FileIncoming(id: 2, root: root2, entries: [e("evil.bin", 4)], rel: [["evil.bin"]])
    try inc2.chunk(index: 0, offset: 0, data: Data("evil".utf8))
    var verr: UInt8 = 0
    do { try inc2.end(index: 0, sha256: Data(SHA256.hash(data: Data("good".utf8)))) } catch let f as FileFailure { verr = f.status }
    check(verr == FileStatus.verify && listAll(root2).isEmpty, "incoming: SHA-256 mismatch rejected, nothing left")

    // Temp names: random part, retried on EEXIST; a temp file that isn't ours is never removed.
    let root4 = tempDir("tmpname")
    defer { try? FileManager.default.removeItem(at: root4) }
    let staging4 = root4.appendingPathComponent(FileIncoming.stagingName)
    try FileManager.default.createDirectory(at: staging4, withIntermediateDirectories: true)
    let theirs = staging4.appendingPathComponent(String(format: ".glide-%08x-0-%016llx.tmp", 4, UInt64(0)))
    try Data("theirs".utf8).write(to: theirs)
    let inc4 = try FileIncoming(id: 4, root: root4, entries: [e("f.txt", 2)], rel: [["f.txt"]])
    inc4.tempToken = { 0 }
    check((try? inc4.chunk(index: 0, offset: 0, data: Data("hi".utf8))) == nil, "temp name: every try taken -> the file fails")
    inc4.abort()
    check((try? Data(contentsOf: theirs)) == Data("theirs".utf8), "temp name: abort after a failed create leaves the other one alone")
    var tokens: [UInt64] = [0, 1]
    inc4.tempToken = { tokens.isEmpty ? 2 : tokens.removeFirst() }
    try inc4.chunk(index: 0, offset: 0, data: Data("hi".utf8))
    try inc4.end(index: 0, sha256: Data(SHA256.hash(data: Data("hi".utf8))))
    check((try? Data(contentsOf: root4.appendingPathComponent("f.txt"))) == Data("hi".utf8) && (try? Data(contentsOf: theirs)) == Data("theirs".utf8)
          && tokens.isEmpty, "temp name: EEXIST retried with new random bits, saved")
    check(Quarantine.read(root4.appendingPathComponent("f.txt").path)?.hasPrefix("0081;") == true, "incoming: file quarantined through its descriptor before the rename")
    // Stale temp files from a dead transfer are swept when receiving starts: only in the
    // receiver's own staging folder, never in the download folder itself.
    let root5 = tempDir("sweep")
    defer { try? FileManager.default.removeItem(at: root5) }
    let old = Date().addingTimeInterval(-7200)
    let staging5 = root5.appendingPathComponent(FileIncoming.stagingName)
    try FileManager.default.createDirectory(at: staging5, withIntermediateDirectories: true)
    let stale = staging5.appendingPathComponent(".glide-00000009-0-00000000000000ab.tmp"), fresh = staging5.appendingPathComponent(".glide-0000000a-0-00000000000000ab.tmp")
    let legacy = staging5.appendingPathComponent(".glide-0000000c-12.part"), notOurs = staging5.appendingPathComponent(".glide-my-notes.part")
    let other = staging5.appendingPathComponent("keep.part"), link = staging5.appendingPathComponent(".glide-0000000b-0-00000000000000ab.part")
    let target = root5.appendingPathComponent("target.txt")
    // A received (or the user's) file that merely has a temp-file name, with an old preserved
    // modification time, in the download folder itself: never touched.
    let received = root5.appendingPathComponent(".glide-0000000d-0-00000000000000ab.part")
    for u in [stale, fresh, legacy, notOurs, other, target, received] { try Data("x".utf8).write(to: u) }
    try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: target.path)
    for u in [stale, legacy, notOurs, other, target, received] { try FileManager.default.setAttributes([.modificationDate: old], ofItemAtPath: u.path) }
    var ltv = [timeval(tv_sec: Int(old.timeIntervalSince1970), tv_usec: 0), timeval(tv_sec: Int(old.timeIntervalSince1970), tv_usec: 0)]
    _ = lutimes(link.path, &ltv)
    _ = try FileIncoming(id: 5, root: root5, entries: [e("g", 0)], rel: [["g"]])
    let left = Set((try? FileManager.default.contentsOfDirectory(atPath: staging5.path)) ?? [])
    check(left == [fresh.lastPathComponent, notOurs.lastPathComponent, other.lastPathComponent, link.lastPathComponent],
          "sweep: only our stale regular temp files go, legacy names too (fresh, other names, symlinks stay) \(left.sorted())")
    check(FileManager.default.fileExists(atPath: received.path) && FileManager.default.fileExists(atPath: target.path),
          "sweep: nothing outside the staging folder is touched (a received .glide-*.part with an old mtime stays)")
    // An empty staging folder is removed by the sweep; a symlink in its place is never followed.
    for u in [fresh, notOurs, other, link] { try FileManager.default.removeItem(at: u) }
    _ = try FileIncoming(id: 6, root: root5, entries: [e("g", 0)], rel: [["g"]])
    check(!FileManager.default.fileExists(atPath: staging5.path), "sweep: an empty staging folder is removed")
    let elsewhere = tempDir("sweep-elsewhere")
    defer { try? FileManager.default.removeItem(at: elsewhere) }
    let victim = elsewhere.appendingPathComponent(".glide-0000000e-0-00000000000000ab.part")
    try Data("x".utf8).write(to: victim)
    try FileManager.default.setAttributes([.modificationDate: old], ofItemAtPath: victim.path)
    try FileManager.default.createSymbolicLink(atPath: staging5.path, withDestinationPath: elsewhere.path)
    _ = try FileIncoming(id: 7, root: root5, entries: [e("g", 0)], rel: [["g"]])
    check(FileManager.default.fileExists(atPath: victim.path), "sweep: a symlinked staging folder is not followed")
    try FileManager.default.removeItem(at: staging5)

    // A symlinked download folder (the user's choice) works, top-level files and folders.
    let realDl = tempDir("realdl"), linkDl = tempDir("linkdl").appendingPathComponent("Downloads")
    defer { try? FileManager.default.removeItem(at: realDl); try? FileManager.default.removeItem(at: linkDl.deletingLastPathComponent()) }
    try FileManager.default.createSymbolicLink(atPath: linkDl.path, withDestinationPath: realDl.path)
    let inc6 = try FileIncoming(id: 6, root: linkDl, entries: [e("top.txt", 1), e("Dir/in.txt", 1)], rel: [["top.txt"], ["Dir", "in.txt"]])
    for i in 0 ..< 2 {
        try inc6.chunk(index: UInt32(i), offset: 0, data: Data("y".utf8))
        try inc6.end(index: UInt32(i), sha256: Data(SHA256.hash(data: Data("y".utf8))))
    }
    try inc6.syncToDisk()
    check(FileManager.default.fileExists(atPath: realDl.appendingPathComponent("top.txt").path)
          && FileManager.default.fileExists(atPath: realDl.appendingPathComponent("Dir/in.txt").path), "incoming: symlinked download folder works")

    // Durability before Done: one volume flush; where unsupported, each file is flushed instead.
    var volumeSyncs = 0
    inc6.syncVolume = { _ in volumeSyncs += 1; errno = ENOTSUP; return -1 }
    try inc6.syncToDisk()
    check(volumeSyncs == 1, "incoming: no volume flush -> every completed file flushed (no error)")

    // An injected quarantine hook sees folders and files (files at their temp name, before the rename).
    let root7 = tempDir("markhook")
    defer { try? FileManager.default.removeItem(at: root7) }
    var marked: [String] = []
    let inc7 = try FileIncoming(id: 7, root: root7, entries: [e("A/b.txt", 1)], rel: [["A", "b.txt"]], mark: { marked.append(($0 as NSString).lastPathComponent) })
    try inc7.chunk(index: 0, offset: 0, data: Data("z".utf8))
    try inc7.end(index: 0, sha256: Data(SHA256.hash(data: Data("z".utf8))))
    check(marked.count == 2 && marked[0] == "A" && marked[1].hasPrefix(".glide-") && Quarantine.read(root7.appendingPathComponent("A/b.txt").path) == nil,
          "incoming: injected mark hook used for folders and files \(marked)")

    // Hostile modification times are ignored, never fatal.
    check([Int64.max, Int64.min, -1, 0, FileTimes.maxMs + 1].allSatisfy { FileTimes.split($0) == nil }
          && FileTimes.split(1_700_000_000_123)! == (1_700_000_000, 123_000) && FileTimes.split(FileTimes.maxMs) != nil, "mtime range check")
    let root3 = tempDir("mtime")
    defer { try? FileManager.default.removeItem(at: root3) }
    let inc3 = try FileIncoming(id: 3, root: root3, entries: [FileEntry(path: "t.txt", size: 1, mtimeMs: .max), FileEntry(path: "u", size: 0, mtimeMs: .min)], rel: [["t.txt"], ["u"]])
    try inc3.chunk(index: 0, offset: 0, data: Data("x".utf8))
    try inc3.end(index: 0, sha256: Data(SHA256.hash(data: Data("x".utf8))))
    try inc3.end(index: 1, sha256: Data(SHA256.hash(data: Data())))
    check(inc3.allDone, "incoming: files with hostile mtimes are saved, mtime ignored")

    // Sender walk: symlinks and special files refused.
    let src = tempDir("src")
    defer { try? FileManager.default.removeItem(at: src) }
    let folder = src.appendingPathComponent("Folder")
    try FileManager.default.createDirectory(at: folder.appendingPathComponent("deep/er"), withIntermediateDirectories: true)
    try Data("a".utf8).write(to: folder.appendingPathComponent("a.txt"))
    try Data("bb".utf8).write(to: folder.appendingPathComponent("deep/er/b.txt"))
    try Data().write(to: folder.appendingPathComponent(".DS_Store"))
    try FileManager.default.createSymbolicLink(atPath: folder.appendingPathComponent("etc").path, withDestinationPath: "/etc")
    try FileManager.default.createSymbolicLink(atPath: src.appendingPathComponent("top-link").path, withDestinationPath: "/etc/hosts")
    mkfifo(folder.appendingPathComponent("fifo").path, 0o644)
    let c = try FileCollector.collect([folder, src.appendingPathComponent("top-link")], limits: FileLimits()).get()
    check(c.files.map(\.entry.path) == ["Folder/a.txt", "Folder/deep/er/b.txt"] && c.total == 3 && c.skipped.count == 3, "collect: symlinks/fifo refused, .DS_Store skipped (\(c.skipped))")
    if case .failure(let f) = FileCollector.collect([folder], limits: FileLimits(maxTotalBytes: 2, maxFiles: 10)) { check(f.status == FileStatus.tooLarge, "collect: size limit") } else { check(false, "collect: size limit") }

    try engineLoopback()
    try transferReportTests()
    try fileClipTests()
}

/// Two engines (host role <-> viewer role) through the real wire encoding.
func engineLoopback() throws {
    let base = tempDir("loop")
    defer { try? FileManager.default.removeItem(at: base) }
    let hostDl = base.appendingPathComponent("host-dl"), viewerDl = base.appendingPathComponent("viewer-dl"), src = base.appendingPathComponent("src")
    try FileManager.default.createDirectory(at: src.appendingPathComponent("Album/nested"), withIntermediateDirectories: true)
    let big = pseudoRandom(3_000_000 + 4321, seed: 7)
    try big.write(to: src.appendingPathComponent("Album/big.bin"))
    try Data("small".utf8).write(to: src.appendingPathComponent("Album/nested/small.txt"))
    try Data().write(to: src.appendingPathComponent("Album/empty.dat"))

    let host = FileTransferEngine(config: .init(downloadDir: hostDl, hostRole: true))
    let viewer = FileTransferEngine(config: .init(downloadDir: viewerDl, hostRole: false))
    host.send = { m, _ in viewer.handle(try! FileMessage.decode(HostMessage.file(m).encoded)) }
    viewer.send = { m, _ in host.handle(try! FileMessage.decode(ClientMessage.file(m).encoded)) }
    // Simulated video backlog: chunks are held back for a while, then flow.
    var backlogPolls = 0
    host.canSendBulk = { backlogPolls += 1; return backlogPolls > 20 }
    let events = DispatchQueue(label: "events")
    var hostEvents: [FileTransferEngine.Event] = [], viewerEvents: [FileTransferEngine.Event] = []
    host.onEvent = { e in events.sync { hostEvents.append(e) } }
    viewer.onEvent = { e in events.sync { viewerEvents.append(e) } }
    host.handle(.caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000))  // what the viewer accepts
    viewer.handle(.caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000))

    func waitFor(_ what: String, _ cond: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(20)
        while Date() < end { if events.sync(execute: cond) { return true }; usleep(10_000) }
        print("    timeout waiting for \(what)")
        return false
    }
    func isReceived(_ e: FileTransferEngine.Event) -> Bool { if case .received = e { return true }; return false }
    func isSent(_ e: FileTransferEngine.Event) -> Bool { if case .sent = e { return true }; return false }
    func isFailed(_ e: FileTransferEngine.Event) -> Bool { if case .failed = e { return true }; return false }

    // Mac -> viewer (host role sends), with the backlog pause.
    host.sendItems([src.appendingPathComponent("Album")])
    check(waitFor("received") { viewerEvents.contains(where: isReceived) && hostEvents.contains(where: isSent) }, "engine: host -> viewer transfer completes despite a video backlog pause")
    check((try? Data(contentsOf: viewerDl.appendingPathComponent("Album/big.bin"))) == big
          && (try? Data(contentsOf: viewerDl.appendingPathComponent("Album/nested/small.txt"))) == Data("small".utf8)
          && FileManager.default.fileExists(atPath: viewerDl.appendingPathComponent("Album/empty.dat").path), "engine: contents verified")
    check(backlogPolls > 20, "engine: chunks waited while canSendBulk was false")

    // Viewer -> Mac: quarantined, no overwrite on repeat.
    viewer.sendItems([src.appendingPathComponent("Album/big.bin")])
    check(waitFor("received 2") { hostEvents.filter(isReceived).count == 1 }, "engine: viewer -> host transfer completes")
    viewer.sendItems([src.appendingPathComponent("Album/big.bin")])
    check(waitFor("received 3") { hostEvents.filter(isReceived).count == 2 }, "engine: second identical transfer completes")
    check((try? Data(contentsOf: hostDl.appendingPathComponent("big (2).bin"))) == big && Quarantine.read(hostDl.appendingPathComponent("big (2).bin").path) != nil,
          "engine: repeat saved as 'big (2).bin', quarantined")

    // Cancel mid-transfer from the receiver: partial file removed, sender told.
    // (The sender is throttled after a few chunks so the cancel lands mid-file.)
    try pseudoRandom(30 << 20, seed: 3).write(to: src.appendingPathComponent("huge.bin"))
    var bulk = 0
    viewer.canSendBulk = { bulk += 1; return bulk <= 3 }
    viewer.sendItems([src.appendingPathComponent("huge.bin")])
    _ = waitFor("started") { hostEvents.contains { if case .started(true, _, _) = $0 { return true }; return false } }
    _ = waitFor("partial file") { listAll(hostDl).contains { $0.hasSuffix(".tmp") } }
    host.cancelAll()
    check(waitFor("viewer failed") { viewerEvents.contains(where: isFailed) }, "engine: receiver cancel reaches the sender")
    check(waitFor("partial file removed") { !listAll(hostDl).contains { $0.hasSuffix(".tmp") } }
          && !FileManager.default.fileExists(atPath: hostDl.appendingPathComponent("huge.bin").path),
          "engine: cancelled transfer leaves no partial file")
    check(waitFor("idle") { !host.busy && !viewer.busy }, "engine: idle after cancel")
    host.stop(); viewer.stop()

    // A receiver that stops acknowledging: the send times out instead of hanging.
    let h2 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("h2"), hostRole: true))
    let v2 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("v2"), hostRole: false))
    h2.stallTimeout = 0.3
    h2.send = { m, _ in v2.handle(try! FileMessage.decode(HostMessage.file(m).encoded)) }
    v2.send = { m, _ in if case .ack = m { return }; h2.handle(try! FileMessage.decode(ClientMessage.file(m).encoded)) }
    var h2Events: [FileTransferEngine.Event] = []
    h2.onEvent = { e in events.sync { h2Events.append(e) } }
    h2.handle(.caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000))
    h2.sendItems([src.appendingPathComponent("huge.bin")])
    check(waitFor("stall timeout") { h2Events.contains { if case let .failed(t) = $0 { return t.contains("stopped acknowledging") }; return false } },
          "engine: a receiver that stops acknowledging times the send out")
    h2.stop(); v2.stop()

    // A receiver that over-acknowledges once (more than was sent), then goes silent: the bogus
    // ack can't make outstanding data look acknowledged, so the send still times out.
    let h4 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("h4"), hostRole: true))
    let v4 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("v4"), hostRole: false))
    h4.stallTimeout = 0.3
    var overAcked = false
    h4.send = { m, _ in v4.handle(try! FileMessage.decode(HostMessage.file(m).encoded)) }
    v4.send = { m, _ in
        switch m {
        case let .ack(id, _): if !overAcked { overAcked = true; h4.handle(.ack(id: id, bytes: .max)) }
        case .done: break
        default: h4.handle(try! FileMessage.decode(ClientMessage.file(m).encoded))
        }
    }
    var h4Events: [FileTransferEngine.Event] = []
    h4.onEvent = { e in events.sync { h4Events.append(e) } }
    h4.handle(.caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000))
    h4.sendItems([src.appendingPathComponent("huge.bin")])
    check(waitFor("over-ack stall") { h4Events.contains { if case let .failed(t) = $0 { return t.contains("stopped acknowledging") }; return false } },
          "engine: an over-acknowledgement doesn't hide a stalled receiver")
    h4.stop(); v4.stop()

    // A sender flooding offers faster than they are answered: at most `maxPendingOffers` wait,
    // the rest are dropped (never queued up), like the Windows receiver.
    let h5 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("h5"), hostRole: true))
    let answers = NSLock()
    var answered = 0
    h5.send = { m, _ in if case .answer = m { answers.lock(); answered += 1; answers.unlock() } }
    let gate = DispatchSemaphore(value: 0)
    h5.queue.async { gate.wait() }  // the queue is busy: offers pile up
    for i in 1 ... 6 { h5.handle(.offer(id: UInt32(i), totalBytes: 1, files: [FileEntry(path: "f\(i)", size: 1, mtimeMs: 0)])) }
    gate.signal()
    h5.queue.sync {}
    answers.lock(); let n5 = answered; answers.unlock()
    check(n5 == FileTransferEngine.maxPendingOffers, "engine: offers beyond \(FileTransferEngine.maxPendingOffers) waiting are dropped (answered \(n5))")
    h5.stop()

    // A pause on our side (video backlog) longer than the stall timeout, nothing unacknowledged:
    // not a stall.
    let h3 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("h3"), hostRole: true))
    let v3 = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("v3"), hostRole: false))
    h3.stallTimeout = 0.2
    h3.send = { m, _ in v3.handle(try! FileMessage.decode(HostMessage.file(m).encoded)) }
    v3.send = { m, _ in h3.handle(try! FileMessage.decode(ClientMessage.file(m).encoded)) }
    let pauseUntil = Date().addingTimeInterval(0.7)
    h3.canSendBulk = { Date() >= pauseUntil }
    var h3Events: [FileTransferEngine.Event] = []
    h3.onEvent = { e in events.sync { h3Events.append(e) } }
    h3.handle(.caps(flags: 3, maxTotalBytes: 8 << 30, maxFiles: 10000))
    h3.sendItems([src.appendingPathComponent("Album/nested/small.txt")])
    check(waitFor("paused send") { h3Events.contains(where: isSent) || h3Events.contains(where: isFailed) } && h3Events.contains(where: isSent),
          "engine: a local backlog pause longer than the stall timeout doesn't fail the send")
    h3.stop(); v3.stop()
}

/// What went over is reported (for the audit log) however a transfer ends and whatever the viewer
/// says about it.
func transferReportTests() throws {
    typealias Event = FileTransferEngine.Event
    let base = tempDir("report")
    defer { try? FileManager.default.removeItem(at: base) }
    let set = base.appendingPathComponent("Set"), big = base.appendingPathComponent("big.bin")
    try FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
    try pseudoRandom(1000, seed: 1).write(to: set.appendingPathComponent("a.bin"))
    try pseudoRandom(2000, seed: 2).write(to: set.appendingPathComponent("b.bin"))
    try pseudoRandom(20 << 20, seed: 3).write(to: big)
    let reports = { (e: [Event], incoming: Bool) in e.compactMap { x -> FileTransferred? in if case .transferred(incoming, let t) = x { return t }; return nil } }
    let saved = { (e: [Event]) in e.contains { if case .sent = $0 { return true }; return false } }

    /// Sends `urls` to a viewer that takes what it gets and confirms nothing, then ends it with
    /// `end`. The events until then, those after, and the bytes sent.
    func run(_ urls: [URL], stall: Double = 60, _ end: (FileTransferEngine, UInt32) -> Void) -> (before: [Event], after: [Event], bytes: UInt64) {
        let e = FileTransferEngine(config: .init(downloadDir: base.appendingPathComponent("dl"), hostRole: true))
        let id = FileMessage.hostIdBit | 1
        var events: [Event] = [], bytes: UInt64 = 0, offered = false  // on e.queue
        e.onEvent = { events.append($0) }
        e.send = { m, _ in
            if case .offer = m { offered = true }
            if case let .chunk(_, _, _, d) = m { bytes += UInt64(d.count) }
        }
        e.stallTimeout = stall
        e.peerLimits = FileLimits(maxTotalBytes: .max, maxFiles: .max)
        e.sendItems(urls)
        check(waitUntil { e.queue.sync { offered } }, "report: the files are read and offered")
        e.handle(.answer(id: id, status: FileStatus.ok, detail: ""))
        e.queue.sync {}
        let before = e.queue.sync { events }
        end(e, id)
        let done = DispatchSemaphore(value: 0)
        e.stop { done.signal() }
        check(done.wait(timeout: .now() + 10) == .success, "report: stop says when it is done")
        e.stop { done.signal() }
        check(done.wait(timeout: .now() + 10) == .success, "report: …the second time too")
        return e.queue.sync { (before, Array(events.dropFirst(before.count)), bytes) }
    }
    let whole = FileTransferred(files: 2, bytes: 3000, names: ["Set"])
    let ends: [(String, (FileTransferEngine, UInt32) -> Void)] = [
        ("the session ends", { _, _ in }),
        ("the viewer cancels", { e, id in e.handle(.cancel(id: id, reason: FileStatus.cancelled, detail: "")) }),
        ("cancelled here", { e, _ in e.cancelAll() }),
        ("the viewer says it has everything", { e, id in e.handle(.done(id: id, files: 3)) }),
    ]
    for (what, end) in ends {
        let all = run([set], end)
        check(reports(all.before, false) == [whole] && reports(all.after, false).isEmpty, "report: everything sent, \(what): reported when it was sent, and once")
        check(saved(all.after) == what.contains("everything"), "report: …saved only if the viewer says so")
        let part = run([set, big], end)
        check(reports(part.before, false).isEmpty && part.bytes > 3000 && part.bytes < 20 << 20
              && reports(part.after, false) == [whole, FileTransferred(files: 1, bytes: part.bytes - 3000, names: ["big.bin"], partial: true)],
              "report: cut short, \(what): the whole files and the part of the next (\(reports(part.after, false)))")
        check(!saved(part.after), "report: …never as saved")
    }
    let stalled = run([set, big], stall: 0.2) { e, _ in _ = waitUntil { !e.busy } }
    check(reports(stalled.after, false).map(\.files) == [2, 1], "report: a transfer that times out")

    // Received: files that arrived before the transfer was cut off stay, so they are reported.
    for (what, end) in ends.dropLast() {
        let dl = base.appendingPathComponent("in-\(what)")
        let e = FileTransferEngine(config: .init(downloadDir: dl, hostRole: true))
        var events: [Event] = []
        e.onEvent = { events.append($0) }
        e.handle(.offer(id: 1, totalBytes: 9, files: [FileEntry(path: "one.txt", size: 2, mtimeMs: 0), FileEntry(path: "Dir/two.txt", size: 3, mtimeMs: 0), FileEntry(path: "Dir/three.txt", size: 4, mtimeMs: 0)]))
        for (i, d) in [Data("ab".utf8), Data("cde".utf8)].enumerated() {
            e.handle(.chunk(id: 1, index: UInt32(i), offset: 0, data: d))
            e.handle(.end(id: 1, index: UInt32(i), sha256: Data(SHA256.hash(data: d))))
        }
        e.handle(.chunk(id: 1, index: 2, offset: 0, data: Data("fg".utf8)))
        end(e, 1)
        let done = DispatchSemaphore(value: 0)
        e.stop { done.signal() }
        check(done.wait(timeout: .now() + 10) == .success && reports(events, true) == [FileTransferred(files: 2, bytes: 5, names: ["one.txt", "Dir"])],
              "report: receiving, \(what): the files that arrived (\(reports(events, true)))")
        check(FileManager.default.fileExists(atPath: dl.appendingPathComponent("one.txt").path), "report: …are on disk")
    }
}

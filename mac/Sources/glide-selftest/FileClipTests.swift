import CryptoKit
import Darwin
import Foundation
import GlideCore

/// Pasting copied files (PROTOCOL.md §6.7), host side: `FileClipHost` against a scripted viewer.
func fileClipTests() throws {
    print("copied files (paste on the viewer):")
    let base = tempDir("fileclip")
    defer { try? FileManager.default.removeItem(at: base) }
    try FileManager.default.createDirectory(at: base.appendingPathComponent("Album/nested"), withIntermediateDirectories: true)
    let big = pseudoRandom(3_000_000, seed: 11)
    try big.write(to: base.appendingPathComponent("Album/big.bin"))
    try Data("small".utf8).write(to: base.appendingPathComponent("Album/nested/small.txt"))
    try Data().write(to: base.appendingPathComponent("Album/zero"))
    try FileManager.default.createSymbolicLink(atPath: base.appendingPathComponent("Album/link").path, withDestinationPath: "/etc/hosts")
    let last = base.appendingPathComponent("last.txt")
    try Data("last".utf8).write(to: last)

    let host = FileClipHost(limits: FileLimits(maxTotalBytes: 10_000_000, maxFiles: 10))
    let lock = NSLock()
    var got: [FileMessage] = [], events: [FileClipHost.Event] = [], unacked: [UInt32: UInt64] = [:], most: UInt64 = 0
    var acking = true, gate = true, listingsLeave = true
    host.send = { m, bulk in
        let m = (try? FileMessage.decode(HostMessage.file(m).encoded)) ?? m
        lock.lock()
        got.append(m)
        var ack: FileMessage?
        if case let .chunk(id, _, _, data) = m {
            unacked[id, default: 0] += UInt64(data.count)
            if acking {
                let total = got.reduce(UInt64(0)) { if case let .chunk(i, _, _, d) = $1, i == id { return $0 + UInt64(d.count) }; return $0 }
                ack = .ack(id: id, bytes: total)
                unacked[id] = 0
            }
            most = max(most, unacked[id]!)
        }
        let leaves = listingsLeave
        lock.unlock()
        var isChunk = false
        if case .chunk = m { isChunk = true }
        if bulk != isChunk { check(false, "only chunks are bulk") }
        if let ack { host.handle(ack) }
        if case let .clipListing(clip, _, _, _, _) = m, leaves { host.listingSent(clip) }
    }
    host.canSendBulk = { lock.lock(); defer { lock.unlock() }; return gate }
    host.onEvent = { e in lock.lock(); events.append(e); lock.unlock() }
    func sync<T>(_ f: () -> T) -> T { lock.lock(); defer { lock.unlock() }; return f() }
    func clear() { host.queue.sync {}; sync { got = []; events = []; unacked = [:]; most = 0 } }
    func wait(_ cond: @escaping () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(10)
        while Date() < end { if sync(cond) { return true }; usleep(2_000) }
        return false
    }
    func ends(_ id: UInt32) -> [UInt32] { got.compactMap { if case let .end(i, index, _) = $0, i == id { return index }; return nil } }
    func cancels(_ id: UInt32) -> [UInt8] { got.compactMap { if case let .cancel(i, reason, _) = $0, i == id { return reason }; return nil } }
    func content(_ id: UInt32, _ index: UInt32) -> Data {
        got.reduce(into: Data()) { if case let .chunk(i, x, off, d) = $1, i == id, x == index, off == UInt64($0.count) { $0.append(d) } }
    }
    func listing(_ clip: UInt32) -> (UInt8, String, [FileEntry])? {
        for case let .clipListing(c, st, detail, _, files) in got.reversed() where c == clip { return (st, detail, files) }
        return nil
    }
    let id: (UInt32) -> UInt32 = { FileMessage.fetchIdBits | $0 }

    host.announce([base.appendingPathComponent("Album"), last])
    host.queue.sync {}
    check(sync { got } == [.clip(clip: 1, items: 2)], "a copy announces the number of items, no names")
    host.handle(.clipFetch(id: id(1), clip: 1, first: 0))
    check(wait { cancels(id(1)) == [FileStatus.nothing] }, "fetching before listing is refused")
    host.handle(.clipList(clip: 1))
    check(wait { listing(1) != nil }, "listing answered")
    let l = sync { listing(1) }
    check(l?.0 == 0 && l?.2.map(\.path) == ["Album/big.bin", "Album/nested/small.txt", "Album/zero", "last.txt"] && l?.1.contains("Album/link") == true,
          "listing: files in order, the link left out and mentioned")

    // A viewer that doesn't read: one list at a time waits for it.
    clear()
    sync { listingsLeave = false }
    for _ in 0..<50 { host.handle(.clipList(clip: 1)) }
    host.queue.sync {}
    check(sync { got.count } == 1, "asking again while the list is on its way sends no second one")
    host.listingSent(1)
    host.handle(.clipList(clip: 1))
    host.queue.sync {}
    check(sync { got.count } == 2, "…and is answered once it left")
    host.listingSent(1)
    sync { listingsLeave = true }

    clear()
    host.handle(.clipFetch(id: id(2), clip: 1, first: 0))
    check(wait { ends(id(2)) == [0, 1, 2, 3] }, "one fetch streams every file in order")
    check(sync { content(id(2), 0) == big && content(id(2), 1) == Data("small".utf8) && content(id(2), 2).isEmpty && content(id(2), 3) == Data("last".utf8) }, "contents arrive")
    check(sync { got.contains(.end(id: id(2), index: 0, sha256: Data(SHA256.hash(data: big)))) }, "SHA-256 of each file")
    host.handle(.done(id: id(2), files: 4))
    let all = FileClipHost.Event.sent(files: 4, bytes: 3_000_009, names: ["Album", "last.txt"], partial: false)
    check(wait { events == [all, .pasted(files: 4, bytes: 3_000_009)] }, "a finished paste is reported once")
    check(host.progress.isEmpty, "no progress afterwards")

    // From the middle, with other ids refused.
    clear()
    host.handle(.clipFetch(id: id(3), clip: 1, first: 3))
    check(wait { ends(id(3)) == [3] } && sync { content(id(3), 3) } == Data("last".utf8), "a fetch can start at any file")
    host.handle(.done(id: id(3), files: 1))
    for (n, bad) in [(id(4), UInt32(4)), (0x8000_0009, 0), (7, 0), (FileMessage.fetchIdBits, 0)] {
        host.handle(.clipFetch(id: n, clip: 1, first: bad))
        check(wait { cancels(n).count == 1 }, "fetch \(String(n, radix: 16)) from file \(bad) refused")
    }

    // What was sent is reported whatever the viewer says; that files arrived only if it says so.
    let pasted = { (e: [FileClipHost.Event]) in e.contains { if case .pasted = $0 { return true }; return false } }
    let sent = { (e: [FileClipHost.Event]) in e.filter { if case .sent = $0 { return true }; return false } }
    clear()
    host.handle(.clipFetch(id: id(5), clip: 1, first: 0))
    check(wait { ends(id(5)).count == 4 }, "a viewer that takes everything…")
    host.handle(.cancel(id: id(5), reason: FileStatus.cancelled, detail: ""))
    host.queue.sync {}
    check(sync { sent(events) == [all] && !pasted(events) }, "…and then cancels: sent, not pasted")
    clear()
    sync { acking = false }
    host.handle(.clipFetch(id: id(6), clip: 1, first: 1))
    host.queue.sync {}
    let small = FileClipHost.Event.sent(files: 3, bytes: 9, names: ["Album", "last.txt"], partial: false)
    check(sync { events } == [small], "a viewer that never acknowledges: reported once everything was sent")
    host.handle(.done(id: id(6), files: 1))
    host.queue.sync {}
    check(sync { events } == [small, .pasted(files: 1, bytes: 5)], "…and not again at the end; pasted is what the viewer says")
    clear()
    host.handle(.clipFetch(id: id(7), clip: 1, first: 0))
    host.queue.sync {}
    check(sync { events.isEmpty }, "a large file waits at the window")
    host.handle(.cancel(id: id(7), reason: FileStatus.cancelled, detail: ""))
    host.queue.sync {}
    check(sync { sent(events) == [.sent(files: 1, bytes: FileMessage.sendWindow, names: ["Album"], partial: true)] && !pasted(events) }, "…the part that was sent is reported as partial")
    sync { acking = true }

    // The session ends during a fetch that nobody acknowledged.
    func leftOver(_ sizes: [Int], afterListing change: ([URL]) throws -> Void = { _ in }) throws -> [FileClipHost.Event] {
        let dir = tempDir("fileclip-end")
        defer { try? FileManager.default.removeItem(at: dir) }
        let urls = sizes.indices.map { dir.appendingPathComponent("f\($0)") }
        for (u, n) in zip(urls, sizes) { try Data(count: n).write(to: u) }
        let h = FileClipHost(limits: FileLimits(maxTotalBytes: 10_000_000, maxFiles: 10))
        var events: [FileClipHost.Event] = []  // on h.queue
        h.onEvent = { events.append($0) }
        h.announce(urls)
        h.handle(.clipList(clip: 1))
        h.queue.sync {}
        try change(urls)
        h.handle(.clipFetch(id: id(1), clip: 1, first: 0))
        h.queue.sync {}
        let done = DispatchSemaphore(value: 0)
        var atDone: [FileClipHost.Event] = []
        h.stop { atDone = events; done.signal() }
        check(done.wait(timeout: .now() + 10) == .success, "stop says when it is done")
        return sent(atDone)
    }
    let window = Int(FileMessage.sendWindow)
    check(try leftOver([100, 1_000_000]) == [.sent(files: 1, bytes: 100, names: ["f0"], partial: false),
                                             .sent(files: 1, bytes: UInt64(FileMessage.chunkMax), names: ["f1"], partial: true)],
          "session ends mid-fetch: the whole file and the part of the next")
    check(try leftOver([window, 100]) == [.sent(files: 1, bytes: UInt64(window), names: ["f0"], partial: false)],
          "…a file whose contents fill the window counts as whole, though its FileEnd is missing")

    // A file that changed after the listing is refused: nothing of it was sent, so nothing of it is
    // reported, whatever the size of the file before it.
    for (what, listed) in [("another size than", 200), ("the same size as", 100)] {
        let got = try leftOver([100, listed]) { urls in
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1_000_000)], ofItemAtPath: urls[1].path)
        }
        check(got == [.sent(files: 1, bytes: 100, names: ["f0"], partial: false)], "a changed file with \(what) the one before it isn't reported as sent (\(got))")
    }

    // A reader that pauses: the window holds, for as long as it takes; four fetches at once.
    clear()
    sync { acking = false }
    for n in 10..<15 { host.handle(.clipFetch(id: id(UInt32(n)), clip: 1, first: 0)) }
    check(wait { cancels(id(14)) == [FileStatus.busy] }, "a fifth fetch at once is refused")
    usleep(50_000)
    check(sync { most } == FileMessage.sendWindow && sync { cancels(id(10)).isEmpty }, "at most the window is sent without an acknowledgement")
    host.handle(.cancel(id: id(10), reason: FileStatus.cancelled, detail: ""))
    host.withdraw()
    host.queue.sync {}
    check(sync { got.last } == .clip(clip: 2, items: 0), "withdrawing is an announcement of nothing")
    sync { acking = true }
    host.handle(.ack(id: id(11), bytes: FileMessage.sendWindow))
    check(wait { ends(id(11)).count == 4 }, "a paused paste goes on, also after something else was copied")
    host.cancelAll()
    check(wait { cancels(id(11)) == [FileStatus.cancelled] && cancels(id(12)) == [FileStatus.cancelled] && cancels(id(13)) == [FileStatus.cancelled] }, "cancel on the Mac ends every fetch")

    // Video first.
    clear()
    sync { gate = false }
    host.handle(.clipFetch(id: id(20), clip: 1, first: 0))
    usleep(30_000)
    check(sync { got.isEmpty }, "chunks wait for the video backlog")
    sync { gate = true }
    check(wait { ends(id(20)).count == 4 }, "…and then flow")
    host.handle(.done(id: id(20), files: 4))

    // Changed or gone since the listing: the file never ends well.
    clear()
    try Data("LAST".utf8).write(to: last)  // same size
    var times = [timespec(tv_sec: 1_000_000, tv_nsec: 0), timespec(tv_sec: 1_000_000, tv_nsec: 0)]
    utimensat(AT_FDCWD, last.path, &times, 0)
    host.handle(.clipFetch(id: id(30), clip: 1, first: 2))
    check(wait { cancels(id(30)) == [FileStatus.sourceChanged] } && sync { ends(id(30)) } == [2], "same size, other time: refused as changed")
    check(sync { got.contains(.cancel(id: id(30), reason: FileStatus.sourceChanged, detail: "last.txt")) }, "…naming the file")
    try FileManager.default.removeItem(at: last)
    host.handle(.clipFetch(id: id(31), clip: 1, first: 3))
    check(wait { cancels(id(31)) == [FileStatus.sourceChanged] }, "a deleted file: refused as changed")
    check(mkfifo(last.path, 0o600) == 0, "a pipe in its place")
    host.handle(.clipFetch(id: id(32), clip: 1, first: 3))
    check(wait { cancels(id(32)) == [FileStatus.sourceChanged] }, "…is refused as changed, without waiting for a writer")
    try FileManager.default.removeItem(at: last)

    // Listings that can't work.
    host.announce([last])  // 3
    host.handle(.clipList(clip: 3))
    check(wait { listing(3)?.0 == FileStatus.nothing && listing(3)?.2.isEmpty == true }, "a missing item fails the listing")
    host.handle(.clipList(clip: 99))
    check(wait { listing(99)?.0 == FileStatus.nothing }, "an unknown clip")
    try pseudoRandom(8_000_000, seed: 1).write(to: base.appendingPathComponent("Album/more.bin"))
    host.announce([base.appendingPathComponent("Album")])  // 4
    host.handle(.clipList(clip: 4))
    check(wait { listing(4)?.0 == FileStatus.tooLarge }, "the host's size limit")
    host.handle(.clipList(clip: 1))
    check(wait { listing(1)?.2.count == 4 }, "an earlier copy keeps its list")
    for _ in 0..<2 { host.announce([base]) }  // 5, 6
    clear()
    host.handle(.clipList(clip: 1))
    check(wait { listing(1)?.0 == FileStatus.nothing }, "only the last \(FileClipHost.clipsKept) copies are kept")

    host.stop()
    clear()
    host.handle(.clipList(clip: 6))
    host.queue.sync {}
    check(sync { got.isEmpty }, "nothing after stop")
    check(FileClipHost.wants(.ack(id: id(1), bytes: 1)) && !FileClipHost.wants(.ack(id: 0x8000_0001, bytes: 1)) && !FileClipHost.wants(.pull), "fetch ids are told from transfer ids")
}

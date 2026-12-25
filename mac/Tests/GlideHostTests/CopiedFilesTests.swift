import Foundation
import GlideCore
import Testing

/// Files copied on this Mac, pasted on the computer it controls (PROTOCOL.md §6.8). That computer is
/// the one that asks, so most of this is about what it does not get.
@Suite struct CopiedFilesTests {
    static func fetch(_ n: UInt32) -> UInt32 { FileMessage.hostFetchIdBit | n }

    /// A viewer's transfers and a computer that asks for whatever a test wants.
    final class Rig: @unchecked Sendable {
        let dir: URL
        let files: ViewerFiles
        private let lock = NSLock()
        private var got: [FileMessage] = []
        private var notices: [ViewerFiles.Notice] = []
        private var audit: [FileTransferred] = []
        private var logged: [String] = []
        private var acks = true
        private var lockedNow = false

        init(permissions: CloudPermissions? = nil, flags: UInt32 = FileMessage.capsReceive | FileMessage.capsPaste, maxFiles: UInt32 = 100) throws {
            dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-copied-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: dir.appendingPathComponent("private/Album"), withIntermediateDirectories: true)
            try Data("one".utf8).write(to: dir.appendingPathComponent("private/Album/1.txt"))
            try Data("three".utf8).write(to: dir.appendingPathComponent("private/Album/2.txt"))
            try Data(count: 1_000_000).write(to: dir.appendingPathComponent("private/big.bin"))
            let box = Box()
            files = ViewerFiles(.init(downloadDir: dir.appendingPathComponent("in"), peer: "Gaming PC", permissions: permissions),
                                send: { m, sent in box.rig?.sent(m); sent?() }, canSendBulk: { true })
            box.rig = self
            files.onNotice = { [weak self] n in self?.with { $0.notices.append(n) } }
            files.onAudit = { [weak self] _, t in self?.with { $0.audit.append(t) } }
            files.onLog = { [weak self] s in self?.with { $0.logged.append(s) } }
            files.isLocked = { [weak self] in self?.with { $0.lockedNow } ?? true }
            files.handle(.caps(flags: flags, maxTotalBytes: 1 << 30, maxFiles: maxFiles))
        }

        final class Box: @unchecked Sendable { weak var rig: Rig? }
        deinit { try? FileManager.default.removeItem(at: dir) }

        private func with<T>(_ f: (Rig) -> T) -> T { lock.withLock { f(self) } }
        private func sent(_ m: FileMessage) {
            guard case let .file(m)? = try? ClientMessage.decode(ClientMessage.file(m).encoded) else { return }
            let ack: FileMessage? = with {
                $0.got.append(m)
                guard $0.acks, case let .chunk(id, _, _, _) = m else { return nil }
                return .ack(id: id, bytes: $0.got.reduce(0) { if case let .chunk(i, _, _, d) = $1, i == id { return $0 + UInt64(d.count) }; return $0 })
            }
            if let ack { files.handle(ack) }
        }

        func stopAnswering() { with { $0.acks = false } }
        func answerAgain() { with { $0.acks = true } }
        /// This Mac.
        func locks(_ on: Bool) { with { $0.lockedNow = on } }
        func url(_ p: String) -> URL { dir.appendingPathComponent("private/" + p) }
        var sent: [FileMessage] { with { $0.got } }
        var told: [ViewerFiles.Notice] { with { $0.notices } }
        var audited: [FileTransferred] { with { $0.audit } }
        var log: [String] { with { $0.logged } }

        func ask(_ m: FileMessage) { files.handle(m) }
        func wait(_ f: () -> Bool) async throws -> Bool {
            for _ in 0..<1000 { if f() { return true }; try await Task.sleep(nanoseconds: 5_000_000) }
            return false
        }
        /// The answer to the last `clipList(clip)`.
        func list(_ clip: UInt32) async throws -> (status: UInt8, names: [String]) {
            let before = sent.count
            ask(.clipList(clip: clip))
            var answer: (UInt8, [String])?
            _ = try await wait {
                for case let .clipListing(c, status, _, _, files) in sent.dropFirst(before) where c == clip { answer = (status, files.map(\.path)) }
                return answer != nil
            }
            return answer ?? (255, [])
        }
        func text(_ id: UInt32, _ index: UInt32) -> String {
            String(decoding: sent.reduce(into: Data()) { if case let .chunk(i, x, _, d) = $1, i == id, x == index { $0 += d } }, as: UTF8.self)
        }
        func cancelled(_ id: UInt32) -> [UInt8] { sent.compactMap { if case let .cancel(i, reason, _) = $0, i == id { return reason }; return nil } }
        func ends(_ id: UInt32) -> Int { sent.filter { if case let .end(i, _, _) = $0 { return i == id }; return false }.count }
    }

    @Test func pastedThere() async throws {
        let r = try Rig(), id = Self.fetch(1)
        #expect(r.files.takesCopied)
        r.files.announce([r.url("Album")])
        #expect(r.sent == [.clip(clip: 1, items: 1)], "a number, no names")
        let l = try await r.list(1)
        #expect(l == (0, ["Album/1.txt", "Album/2.txt"]), "names relative to what was copied")
        #expect(r.told.isEmpty)
        r.ask(.clipFetch(id: id, clip: 1, first: 0))
        #expect(try await r.wait { r.ends(id) == 2 })
        #expect(r.text(id, 0) == "one" && r.text(id, 1) == "three")
        #expect(r.files.state?.busy == true)
        r.ask(.done(id: id, files: 2))
        #expect(try await r.wait { r.told.count == 2 })
        #expect(r.told == [.started(incoming: false, files: 2, bytes: 8), .sent(files: 2, bytes: 8)], "shown like the Mac's own transfers")
        #expect(r.audited == [.init(files: 2, bytes: 8, names: ["Album"])])
        #expect(r.files.state?.busy == false)
        #expect(!r.log.contains { $0.contains("Album") || $0.contains("private") || $0.contains(".txt") })
        // Again and again, it is said once.
        for n: UInt32 in 2...4 {
            r.ask(.clipFetch(id: Self.fetch(n), clip: 1, first: 0))
            #expect(try await r.wait { r.ends(Self.fetch(n)) == 2 })
            r.ask(.cancel(id: Self.fetch(n), reason: FileStatus.cancelled, detail: ""))
        }
        #expect(try await r.wait { r.files.state?.busy == false })
        #expect(r.told.count == 2)
    }

    @Test func thePersonHearsOfEverythingThatIsRead() async throws {
        let r = try Rig()
        r.files.announce([r.url("Album")])
        #expect(try await r.list(1).status == 0)
        // The last file first, then more of them.
        for (n, first): (UInt32, UInt32) in [(1, 1), (2, 0), (3, 1), (4, 0)] {
            r.ask(.clipFetch(id: Self.fetch(n), clip: 1, first: first))
            #expect(try await r.wait { r.ends(Self.fetch(n)) == 2 - Int(first) })
            r.ask(.cancel(id: Self.fetch(n), reason: FileStatus.cancelled, detail: ""))
        }
        #expect(try await r.wait { r.files.state?.busy == false })
        #expect(r.told == [.started(incoming: false, files: 1, bytes: 5), .started(incoming: false, files: 2, bytes: 8)])
    }

    /// Privacy 2: a computer that asks without a paste gets nothing that is no longer on the clipboard.
    @Test func whatWasReplacedIsNotListed() async throws {
        let r = try Rig()
        r.files.announce([r.url("Album")])  // 1: never listed
        r.files.announce([r.url("big.bin")])  // 2
        #expect(try await r.list(1) == (FileStatus.nothing, []))
        #expect(try await r.list(2) == (0, ["big.bin"]))
        r.files.withdraw()  // 3
        #expect(r.sent.last == .clip(clip: 3, items: 0))
        #expect(try await r.list(2) == (0, ["big.bin"]), "listed before: a running paste can finish")
        for clip: UInt32 in [0, 1, 3, 4, 99] { #expect(try await r.list(clip) == (FileStatus.nothing, []), "clip \(clip)") }
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(1)) == [FileStatus.nothing] }, "contents need a list first")
        #expect(r.told.isEmpty && r.audited.isEmpty, "and nobody is bothered")
    }

    /// Privacy 2: the clipboard changed a moment ago, and the 4 Hz look at it hasn't noticed yet.
    @Test func theClipboardIsCheckedBeforeEveryList() async throws {
        let r = try Rig()
        r.files.announce([r.url("Album")])
        r.files.beforeListing = { list in r.files.withdraw(); list() }
        #expect(try await r.list(1) == (FileStatus.nothing, []))
    }

    /// Privacy 3.
    @Test func cancelHoldsUntilSomethingIsCopiedAgain() async throws {
        let r = try Rig(), id = Self.fetch(7)
        r.stopAnswering()
        r.files.announce([r.url("big.bin")])
        _ = try await r.list(1)
        r.ask(.clipFetch(id: id, clip: 1, first: 0))
        #expect(try await r.wait { r.files.state?.progress == "Sending 1 file, 0%" })
        r.files.cancelAll()
        #expect(try await r.wait { r.cancelled(id) == [FileStatus.cancelled] })
        r.ask(.clipFetch(id: Self.fetch(8), clip: 1, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(8)) == [FileStatus.cancelled] })
        #expect(try await r.list(1).status == FileStatus.cancelled)
        #expect(r.audited == [.init(files: 1, bytes: FileMessage.sendWindow, names: ["big.bin"], partial: true)], "what left is recorded")
        #expect(r.files.state?.busy == false)
        r.files.announce([r.url("big.bin")])
        #expect(try await r.list(2) == (0, ["big.bin"]))
    }

    /// A paste can be many fetches, one after the other. Cancel holds between two of them too.
    @Test func cancelHoldsBetweenTwoFetches() async throws {
        let r = try Rig()
        r.files.announce([r.url("Album")])
        _ = try await r.list(1)
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 1))
        #expect(try await r.wait { r.ends(Self.fetch(1)) == 1 })
        r.ask(.done(id: Self.fetch(1), files: 1))
        #expect(try await r.wait { r.files.state?.busy == false })
        r.files.cancelAll()
        r.ask(.clipFetch(id: Self.fetch(2), clip: 1, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(2)) == [FileStatus.cancelled] })
    }

    /// Privacy 6: a locked Mac gives no list and starts no fetch.
    @Test func nothingIsPastedWhileThisMacIsLocked() async throws {
        let r = try Rig()
        r.files.announce([r.url("Album")])
        r.locks(true)
        #expect(try await r.list(1) == (FileStatus.declined, []))
        r.locks(false)
        #expect(try await r.list(1) == (0, ["Album/1.txt", "Album/2.txt"]), "the same copy, once it is unlocked")
        r.locks(true)
        #expect(try await r.list(1) == (FileStatus.declined, []), "listed before the lock, asked for again")
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(1)) == [FileStatus.declined] })
        #expect(r.text(Self.fetch(1), 0).isEmpty && r.told.isEmpty && r.audited.isEmpty, "and nobody is bothered")
        let details = r.sent.compactMap { m -> String? in
            switch m {
            case let .clipListing(_, FileStatus.declined, detail, _, _), let .cancel(_, _, detail): return detail
            default: return nil
            }
        }
        #expect(details == Array(repeating: "The other computer is locked", count: 3))

        r.locks(false)
        r.ask(.clipFetch(id: Self.fetch(2), clip: 1, first: 0))
        #expect(try await r.wait { r.ends(Self.fetch(2)) == 2 })
        #expect(r.cancelled(Self.fetch(2)).isEmpty)
    }

    /// Privacy 6: what was pasted before the lock arrives, all of it.
    @Test func aPasteThatRunsWhenThisMacLocksGoesOn() async throws {
        let r = try Rig(), id = Self.fetch(1)
        r.stopAnswering()
        r.files.announce([r.url("big.bin"), r.url("Album/2.txt")])
        #expect(try await r.list(1) == (0, ["big.bin", "2.txt"]))
        r.ask(.clipFetch(id: id, clip: 1, first: 0))
        #expect(try await r.wait { r.files.state?.busy == true })
        r.locks(true)
        r.ask(.clipFetch(id: Self.fetch(2), clip: 1, first: 1))
        #expect(try await r.wait { r.cancelled(Self.fetch(2)) == [FileStatus.declined] }, "a new one isn't started")
        #expect(r.ends(id) == 0, "it waits in the first file")

        let sent = r.sent.reduce(UInt64(0)) { if case let .chunk(i, _, _, d) = $1, i == id { return $0 + UInt64(d.count) }; return $0 }
        r.answerAgain()
        r.ask(.ack(id: id, bytes: sent))
        #expect(try await r.wait { r.ends(id) == 2 }, "both files")
        #expect(r.text(id, 0).utf8.count == 1_000_000 && r.text(id, 1) == "three" && r.cancelled(id).isEmpty)
        r.ask(.done(id: id, files: 2))
        #expect(try await r.wait { r.told.last == .sent(files: 2, bytes: 1_000_005) })

        r.locks(false)
        r.ask(.clipFetch(id: Self.fetch(3), clip: 1, first: 1))
        #expect(try await r.wait { r.ends(Self.fetch(3)) == 1 }, "a new one, once it is unlocked")
    }

    /// Unlike a clipboard that merely changed, sync that was turned off ends everything.
    @Test func nothingIsReadAfterSyncIsTurnedOff() async throws {
        let r = try Rig()
        r.stopAnswering()
        r.files.announce([r.url("big.bin")])
        _ = try await r.list(1)
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 0))
        #expect(try await r.wait { r.files.state?.busy == true })
        r.files.revokeCopied()
        #expect(try await r.wait { r.cancelled(Self.fetch(1)) == [FileStatus.cancelled] })
        #expect(try await r.list(1) == (FileStatus.nothing, []))
        r.ask(.clipFetch(id: Self.fetch(2), clip: 1, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(2)) == [FileStatus.nothing] })
        #expect(r.audited.count == 1, "what left before is recorded")
    }

    /// The other computer can't hide a paste, or keep one, by changing what it says about itself.
    @Test func capsDontHideAPaste() async throws {
        #expect(try !Rig(flags: FileMessage.capsPaste).files.takesCopied, "it says it takes no files")
        let r = try Rig()
        r.stopAnswering()
        r.files.announce([r.url("big.bin")])
        _ = try await r.list(1)
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 0))
        #expect(try await r.wait { r.files.state?.busy == true })
        r.files.handle(.caps(flags: 0, maxTotalBytes: 0, maxFiles: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(1)) == [FileStatus.cancelled] })
        #expect(!r.files.takesCopied)
    }

    /// Privacy 4: no text that goes there says where the files are on this Mac.
    @Test func noFolderIsNamed() async throws {
        let r = try Rig()
        try FileManager.default.createSymbolicLink(at: r.url("Album/link"), withDestinationURL: r.url("big.bin"))
        r.files.announce([r.url("Album"), r.url("gone.txt")])  // 1
        _ = try await r.list(1)
        r.files.announce([r.url("Album")])  // 2
        _ = try await r.list(2)
        try FileManager.default.removeItem(at: r.url("Album/1.txt"))
        r.ask(.clipFetch(id: Self.fetch(1), clip: 2, first: 0))
        #expect(try await r.wait { r.cancelled(Self.fetch(1)) == [FileStatus.sourceChanged] })
        let details = r.sent.compactMap { m -> String? in
            switch m {
            case let .clipListing(_, _, detail, _, _), let .cancel(_, _, detail): return detail
            default: return nil
            }
        }
        #expect(details.count == 3 && details.allSatisfy { !$0.isEmpty && !$0.contains("private") && !$0.contains(r.dir.lastPathComponent) }, "\(details)")
    }

    @Test(arguments: [
        (FileMessage.capsReceive, nil, false),  // an older PC, or one whose clipboard sync is off
        (FileMessage.capsReceive | FileMessage.capsPaste, nil, true),
        (FileMessage.capsReceive | FileMessage.capsPaste, CloudPermissions(control: true, clipboard: .toHost, files: .toHost, audio: false), true),
        (FileMessage.capsReceive | FileMessage.capsPaste, CloudPermissions(control: false, clipboard: .both, files: .both, audio: true), false),
        (FileMessage.capsReceive | FileMessage.capsPaste, CloudPermissions(control: true, clipboard: .toViewer, files: .both, audio: true), false),
        (FileMessage.capsReceive | FileMessage.capsPaste, CloudPermissions(control: true, clipboard: .both, files: .toViewer, audio: true), false),
    ] as [(UInt32, CloudPermissions?, Bool)])
    func onlyWhatBothSidesAndTheSessionAllow(flags: UInt32, permissions: CloudPermissions?, ok: Bool) async throws {
        let r = try Rig(permissions: permissions, flags: flags)
        #expect(r.files.takesCopied == ok)
        r.files.announce([r.url("Album")])
        r.ask(.clipList(clip: 1))
        r.ask(.clipFetch(id: Self.fetch(1), clip: 1, first: 0))
        if ok {
            #expect(try await r.wait { r.sent.count > 1 })
        } else {
            try await Task.sleep(nanoseconds: 100_000_000)
            #expect(r.sent.isEmpty)
        }
    }

    @Test func theOtherComputersLimitsCount() async throws {
        let r = try Rig(maxFiles: 1)
        r.files.announce([r.url("Album")])
        #expect(try await r.list(1) == (FileStatus.tooLarge, []))
    }

    @Test func idsSayWhoseTransferItIs() {
        for (id, viewer, host) in [(UInt32(1), false, false), (0x4000_0000, false, false), (0x4000_0001, false, true), (0x7FFF_FFFF, false, true),
                                   (0x8000_0001, false, false), (0xC000_0001, true, false)] {
            #expect(FileClipHost.wants(.ack(id: id, bytes: 1)) == viewer && FileClipHost.wants(.ack(id: id, bytes: 1), from: .host) == host)
        }
    }

    /// Privacy 1. A class: `#expect` takes no mutating calls.
    final class Gate {
        var gate = CopiedFilesGate()
        func copied(_ s: String, _ marker: Int, keyboard: Bool) -> CopiedFilesGate.Step { gate.copied([URL(fileURLWithPath: s)], marker: marker, keyboard: keyboard) }
        func look(_ marker: Int, keyboard: Bool) -> CopiedFilesGate.Step { gate.look(marker: marker, keyboard: keyboard) }
        func replaced() -> CopiedFilesGate.Step { gate.replaced() }
    }

    @Test func announcedOnlyWithTheKeyboard() {
        let g = Gate(), a = [URL(fileURLWithPath: "/a")], b = [URL(fileURLWithPath: "/b")]
        #expect(g.look(1, keyboard: true) == .none)
        #expect(g.copied("/a", 2, keyboard: false) == .none, "another window is in front")
        #expect(g.look(2, keyboard: false) == .none)
        #expect(g.look(2, keyboard: true) == .announce(a), "the user came back")
        #expect(g.look(2, keyboard: true) == .none, "once")

        #expect(g.copied("/b", 3, keyboard: false) == .withdraw, "the files announced before are gone")
        #expect(g.look(4, keyboard: true) == .none, "the clipboard has changed meanwhile")
        #expect(g.look(3, keyboard: true) == .none, "never again")

        #expect(g.copied("/b", 5, keyboard: false) == .none)
        #expect(g.replaced() == .none)
        #expect(g.look(5, keyboard: true) == .none)
        #expect(g.copied("/b", 6, keyboard: true) == .announce(b))
        #expect(g.replaced() == .withdraw && g.replaced() == .none)
    }
}

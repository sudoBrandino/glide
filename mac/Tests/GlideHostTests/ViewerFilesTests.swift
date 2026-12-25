import Foundation
import GlideCore
import Testing

/// File transfer when this Mac controls another computer (PROTOCOL.md §6).
@Suite struct ViewerFilesTests {
    /// A viewer's transfers connected to a host's engine, through the real encoding.
    final class Pair: @unchecked Sendable {
        let dir: URL
        let host: FileTransferEngine
        let viewer: ViewerFiles
        private let lock = NSLock()
        private var notices: [ViewerFiles.Notice] = []
        private var audit: [(sent: Bool, FileTransferred)] = []
        private var hostEvents: [FileTransferEngine.Event] = []

        init(permissions: CloudPermissions? = nil, copied: [String] = []) throws {
            dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-viewer-files-\(UUID().uuidString)")
            for d in ["mac/album", "pc"] { try FileManager.default.createDirectory(at: dir.appendingPathComponent(d), withIntermediateDirectories: true) }
            try Data("from the Mac".utf8).write(to: dir.appendingPathComponent("mac/album/a.txt"))
            try Data("from the PC".utf8).write(to: dir.appendingPathComponent("pc/note.txt"))
            let h = FileTransferEngine(config: .init(downloadDir: dir.appendingPathComponent("pc/in"), hostRole: true))
            host = h
            h.peerLimits = FileLimits(maxTotalBytes: .max, maxFiles: .max)
            let urls = copied.map { [dir] in dir.appendingPathComponent($0) }
            viewer = ViewerFiles(.init(downloadDir: dir.appendingPathComponent("mac/in"), peer: "Gaming PC", permissions: permissions), send: { m, sent in
                if case let .file(m)? = try? ClientMessage.decode(ClientMessage.file(m).encoded) {
                    if case .pull = m {
                        h.send(.pullResult(status: urls.isEmpty ? FileStatus.nothing : FileStatus.ok, detail: urls.isEmpty ? "No files\nthere" : ""), false)
                        h.sendItems(urls)
                    } else {
                        h.handle(m)
                    }
                }
                sent?()
            }, canSendBulk: { true })
            h.send = { [viewer] m, _ in if case let .file(m)? = try? HostMessage.decode(HostMessage.file(m).encoded) { viewer.handle(m) } }
            h.onEvent = { [weak self] e in self?.lock.withLock { self?.hostEvents.append(e) } }
            viewer.onNotice = { [weak self] n in self?.lock.withLock { self?.notices.append(n) } }
            viewer.onAudit = { [weak self] sent, t in self?.lock.withLock { self?.audit.append((sent, t)) } }
        }

        deinit {
            viewer.stop()
            host.stop()
            try? FileManager.default.removeItem(at: dir)
        }

        func caps(_ flags: UInt32) { viewer.handle(.caps(flags: flags, maxTotalBytes: 1 << 30, maxFiles: 100)) }
        func url(_ p: String) -> URL { dir.appendingPathComponent(p) }
        func text(_ p: String) -> String? { try? String(contentsOf: url(p), encoding: .utf8) }
        var audited: [(sent: Bool, FileTransferred)] { lock.withLock { audit } }

        func notice(_ what: (ViewerFiles.Notice) -> Bool) async throws -> ViewerFiles.Notice? {
            for _ in 0..<1000 {
                if let n = lock.withLock({ notices.first(where: what) }) { return n }
                try await Task.sleep(nanoseconds: 10_000_000)
            }
            return nil
        }
    }

    static let both = FileMessage.capsReceive | FileMessage.capsSend

    @Test func filesGoBothWays() async throws {
        let p = try Pair(copied: ["pc/note.txt"])
        #expect(p.viewer.state == nil, "nothing is offered before the PC said what it can do")
        p.caps(Self.both)
        #expect(p.viewer.state == .init(sends: true, gets: true))

        p.viewer.send([p.url("mac/album")])
        #expect(try await p.notice { $0 == .sent(files: 1, bytes: 12) } != nil)
        #expect(p.text("pc/in/album/a.txt") == "from the Mac")

        p.viewer.get()
        let got = try await p.notice { if case .received = $0 { return true } else { return false } }
        #expect(p.text("mac/in/note.txt") == "from the PC")
        if case let .received(files, bytes, items)? = got { #expect(files == 1 && bytes == 11 && items.map(\.lastPathComponent) == ["note.txt"]) }

        #expect(p.audited.map(\.sent) == [true, false])
        #expect(p.audited.map(\.1) == [.init(files: 1, bytes: 12, names: ["album"]), .init(files: 1, bytes: 11, names: ["note.txt"])])
    }

    /// The PC is locked while it sends the first of two files that were asked for.
    @Test func lockedInTheMiddle() async throws {
        let p = try Pair()
        try Data("the second".utf8).write(to: p.url("pc/z.txt"))
        p.caps(Self.both)
        var asked = 0
        p.host.sendItems([p.url("pc/note.txt"), p.url("pc/z.txt")], withheld: {
            asked += 1  // before the offer, before the first file, before the second
            return asked > 2 ? "The other computer is locked" : nil
        })
        let end = try await p.notice { if case .failed = $0 { return true } else { return false } }
        #expect(end == .failed("Gaming PC stopped sending files (The other computer is locked)"))
        #expect(p.text("mac/in/note.txt") == "from the PC", "what arrived stays")
        #expect(try FileManager.default.contentsOfDirectory(atPath: p.url("mac/in").path).filter { !$0.hasPrefix(".") } == ["note.txt"])
        #expect(p.audited.map(\.1) == [.init(files: 1, bytes: 11, names: ["note.txt"])])
        #expect(p.viewer.state?.busy == false)
    }

    @Test func nothingCopiedThere() async throws {
        let p = try Pair()
        p.caps(Self.both)
        p.viewer.get()
        #expect(try await p.notice { _ in true } == .info("No files there"), "one line, whatever the other computer sends")
    }

    @Test(arguments: [
        // An older or restricted PC, then what a managed session allows.
        (FileMessage.capsSend, nil, false, true),
        (FileMessage.capsReceive, nil, true, false),
        (both, CloudPermissions(control: true, clipboard: .both, files: .toHost, audio: true), true, false),
        (both, CloudPermissions(control: true, clipboard: .both, files: .toViewer, audio: true), false, true),
        (both, CloudPermissions(control: false, clipboard: .both, files: .both, audio: true), false, true),
    ] as [(UInt32, CloudPermissions?, Bool, Bool)])
    func onlyWhatBothSidesAllow(flags: UInt32, permissions: CloudPermissions?, sends: Bool, gets: Bool) async throws {
        let p = try Pair(permissions: permissions, copied: ["pc/note.txt"])
        p.caps(flags)
        #expect(p.viewer.state == .init(sends: sends, gets: gets))
        if !sends {
            p.viewer.send([p.url("mac/album")])
            #expect(try await p.notice { _ in true } == .failed("Gaming PC doesn't accept files"))
        } else {
            p.viewer.get()
            #expect(try await p.notice { _ in true } == .failed("Gaming PC doesn't send files"))
        }
        // A PC that offers files anyway.
        if permissions?.files == .toHost {
            p.host.sendItems([p.url("pc/note.txt")])
            try await Task.sleep(nanoseconds: 200_000_000)
            #expect(!FileManager.default.fileExists(atPath: p.url("mac/in").path))
        }
    }

    @Test func noFilesInThisSession() throws {
        let p = try Pair(permissions: CloudPermissions(control: true, clipboard: .both, files: .off, audio: true))
        p.caps(Self.both)
        #expect(p.viewer.state == nil)
        p.caps(0)
        #expect(p.viewer.state == nil)
    }

    @Test func negotiationAndSetting() throws {
        #expect(ViewerHello.caps(clipboard: true, files: true, udp: true).contains(.files))
        #expect(!ViewerHello.caps(clipboard: true, files: false, udp: true).contains(.files))
        #expect(!ViewerHello.caps(clipboard: true, files: true, udp: true).contains(.fileClip), "not if macOS didn't mount their folder")
        #expect(ViewerHello.caps(clipboard: false, files: true, udp: true, pastes: true).contains(.fileClip), "sync may go on later")
        #expect(!ViewerHello.caps(clipboard: true, files: false, udp: true, pastes: true).contains(.fileClip))
        #expect(ViewerHello.caps(clipboard: true, files: true, udp: true).contains(.viewerFileClip))
        #expect(ViewerHello.caps(clipboard: false, files: true, udp: true).contains(.viewerFileClip), "sync may go on later")
        #expect(!ViewerHello.caps(clipboard: true, files: false, udp: true).contains(.viewerFileClip))
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8)).files)
        #expect(try !JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(ViewerConfig(files: false))).files)
    }

    @Test func menu() {
        var m = SessionMenuState(computer: "Gaming PC", streaming: true)
        #expect(SessionMenu.submenu(.files, m) == nil)
        m.files = .init(sends: true, gets: true)
        #expect(SessionMenu.submenu(.files, m) == [
            .command(.sendFiles, "Send Files to the PC…"), .command(.getFiles, "Get Files Copied on the PC"),
            .command(.cancelFiles, "Cancel File Transfer", enabled: false), .separator, .command(.showReceivedFiles, "Show Received Files"),
        ])
        #expect(m.barTitle == "Gaming PC")
        m.files = .init(sends: false, gets: false, shows: true)
        #expect(SessionMenu.submenu(.files, m)?.prefix(2) == [.command(.showFiles, "Show Files on the PC"), .separator])
        // Clipboard sharing is off there, but files can still be picked in its folders.
        #expect(SessionMenu.submenu(.files, m)?.last == .command(.cancelFiles, "Cancel File Transfer", enabled: false))
        m.files?.downloads = true
        #expect(SessionMenu.submenu(.files, m)?.last == .command(.showReceivedFiles, "Show Received Files"))
        m.files = .init(sends: true, gets: false, busy: true, progress: "Sending 3 files, 45%")
        #expect(m.barTitle == "Gaming PC · Sending 3 files, 45%")
        #expect(SessionMenu.submenu(.files, m) == [
            .info("Sending 3 files, 45%"), .separator, .command(.sendFiles, "Send Files to the PC…"), .command(.cancelFiles, "Cancel File Transfer"),
        ])
    }

    /// The files window has a connection of its own, on which no host says that it sends copied files (§15.1).
    @Test func aConnectionForFilesOnlyDownloads() throws {
        let p = try Pair()
        p.caps(FileMessage.capsFolders | FileMessage.capsReceive | FileMessage.capsResume)
        #expect(p.viewer.state == .init(sends: true, gets: false, shows: true, downloads: true))
        p.caps(FileMessage.capsReceive | FileMessage.capsSend)
        #expect(p.viewer.state == .init(sends: true, gets: true))
        // The organization lets files go in only.
        let inOnly = try Pair(permissions: CloudPermissions(control: true, clipboard: .both, files: .toHost, audio: true))
        inOnly.caps(FileMessage.capsFolders | FileMessage.capsReceive)
        #expect(inOnly.viewer.state?.shows == true && inOnly.viewer.state?.downloads == false)
    }

    @Test func theLogNamesNoFiles() {
        let dir = URL(fileURLWithPath: "/tmp/Glide")
        let all: [ViewerFiles.Notice] = [
            .started(incoming: false, files: 1, bytes: 9), .received(files: 1, bytes: 9, items: [dir.appendingPathComponent("salary.pdf")]),
            .sent(files: 1, bytes: 9), .failed("File transfer failed: salary.pdf changed"), .info("Skipped 1 file (links or special files): salary.pdf"),
        ]
        for n in all { #expect(!n.logText.contains("salary") && !n.logText.contains("/tmp")) }
        #expect(all[1].logText.hasPrefix("received 1 file ("))
    }
}

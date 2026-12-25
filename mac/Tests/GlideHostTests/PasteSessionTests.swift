import Foundation
@testable import GlideCore
import Testing

/// Files copied on the computer that is controlled from this Mac, pasted here, through a session (PROTOCOL.md §6.7).
@Suite struct PasteSessionTests {
    /// The other end is the real sender of a host.
    final class Rig: @unchecked Sendable {
        let dir: URL, host = FileClipHost(limits: FileLimits(), peer: .viewer), paste: FilePaste, viewer: ViewerFiles
        let events = FilesGoOnTests.Box([FilePaste.Event]()), asked = FilesGoOnTests.Box([FileMessage]())

        init(permissions: CloudPermissions? = nil, size: Int = 5) throws {
            dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-paste-session-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            try FilePasteTests.contents(0, size).write(to: dir.appendingPathComponent("a.txt"))
            paste = FilePaste(.viewer, limits: FileLimits()) { [events] e in events.with { $0.append(e) } }
            var o = ViewerFiles.Options(downloadDir: dir.appendingPathComponent("in"), peer: "Gaming PC", permissions: permissions)
            o.paste = paste
            viewer = ViewerFiles(o, send: { [asked, host] m, sent in
                asked.with { $0.append(m) }
                if FileClipHost.wants(m) { host.handle(m) }
                sent?()
            }, canSendBulk: { true })
            host.send = { [weak viewer, weak host] m, bulk in
                viewer?.handle(m)
                if case let .clipListing(clip, _, _, _, _) = m { host?.listingSent(clip) }
                if bulk { host?.kick() }
            }
        }
        deinit { viewer.stop(); host.stop(); try? FileManager.default.removeItem(at: dir) }

        /// `flags`: what the other computer says it can do.
        func copy(_ flags: UInt32 = FileMessage.capsReceive | FileMessage.capsSend | FileMessage.capsClip) {
            viewer.handle(.caps(flags: flags, maxTotalBytes: 1 << 30, maxFiles: 100))
            host.announce([dir.appendingPathComponent("a.txt")])
        }
        func reader() throws -> FilePaste.Reader {
            let c = try #require(paste.current), l = try paste.listing(gen: c.gen, clip: c.id).get()
            return try #require(paste.reader(l, item: 0))
        }
    }

    @Test func pastedHere() async throws {
        let r = try Rig()
        r.copy()
        #expect(r.asked.now.isEmpty && r.viewer.state?.busy == false, "copying alone asks for nothing")
        #expect(try FilePasteTests.all(try r.reader()) == FilePasteTests.contents(0, 5))
        try await FilesGoOnTests.eventually("the audit hears of it") { r.events.now.contains(.pasted(files: 1, bytes: 5, names: ["a.txt"])) }
    }

    @Test func itShowsAndCanBeCancelled() async throws {
        let r = try Rig(size: 8 << 20)
        r.copy()
        let f = try r.reader()
        _ = try f.read(4 << 20)
        #expect(r.viewer.state?.busy == true)
        #expect(r.viewer.state?.progress?.hasPrefix("Receiving 1 file, ") == true)
        r.viewer.cancelAll()
        #expect(throws: FilePaste.Failure.cancelled) { try FilePasteTests.all(f) }
        #expect(r.paste.current != nil, "it can be pasted again")
    }

    @Test func itEndsWithTheSession() throws {
        let r = try Rig(size: 8 << 20)
        r.copy()
        let f = try r.reader()
        _ = try f.read(10)
        r.viewer.stop()
        #expect(r.paste.current == nil)
        #expect(throws: FilePaste.Failure.self) { try FilePasteTests.all(f) }
    }

    /// The other computer announces files anyway. It has to say that it can (an older one can't), and a managed session
    /// has to allow both the clipboard and files in this direction. View only is enough: this Mac only takes.
    @Test(arguments: [
        (FileMessage.capsSend | FileMessage.capsClip, nil, true),
        (FileMessage.capsSend, nil, false),
        (FileMessage.capsClip, CloudPermissions(control: false, clipboard: .toViewer, files: .toViewer, audio: false), true),
        (FileMessage.capsClip, CloudPermissions(control: true, clipboard: .toHost, files: .both, audio: false), false),
        (FileMessage.capsClip, CloudPermissions(control: true, clipboard: .both, files: .toHost, audio: false), false),
        (FileMessage.capsClip, CloudPermissions(control: true, clipboard: .off, files: .both, audio: false), false),
    ] as [(UInt32, CloudPermissions?, Bool)])
    func onlyWhatBothSidesAllow(flags: UInt32, permissions: CloudPermissions?, ok: Bool) throws {
        let r = try Rig(permissions: permissions)
        r.copy(flags)
        #expect((r.paste.current != nil) == ok)
        #expect(ManagedPermissions.viewerCaps([.fileClip], permissions ?? .full).contains(.fileClip) == ok || permissions == nil)
        if !ok { #expect(r.asked.now.isEmpty) }
    }

    /// This Mac says that it can paste a viewer's files only if it takes files at all, and the viewer controls it.
    @Test func whatThisMacSays() {
        func says(_ p: CloudPermissions?, receive: Bool = true, pastes: Bool = true) -> Bool {
            ManagedPermissions.hostFileCapsFlags(p, receiveSetting: receive, pastes: pastes) & FileMessage.capsPaste != 0
        }
        #expect(says(nil) && says(.full))
        #expect(!says(nil, receive: false) && !says(nil, pastes: false))
        #expect(!says(CloudPermissions(control: false, clipboard: .both, files: .both, audio: true)), "view only")
        #expect(!says(CloudPermissions(control: true, clipboard: .toViewer, files: .both, audio: true)))
        #expect(!says(CloudPermissions(control: true, clipboard: .both, files: .toViewer, audio: true)))
    }

    /// Going on (§6.9) is judged like asking for the list, and only the viewer asks. The same table as in `perms.rs`.
    @Test(arguments: [true, false], [DataDirection.both, .toHost, .toViewer, .off]) func whoMayGoOn(control: Bool, clipboard: DataDirection) {
        for files in [DataDirection.both, .toHost, .toViewer, .off] {
            let p = CloudPermissions(control: control, clipboard: clipboard, files: files, audio: false)
            for (id, ok) in [(UInt32(0xC000_0001), ManagedPermissions.hostSendsCopiedFiles(p)), (0x4000_0001, ManagedPermissions.viewerSendsCopiedFiles(p))] {
                let ask = FileMessage.resume(id: id, offer: Data(count: 32), index: 0, offset: 0)
                let says = { (s: UInt8) in FileMessage.resumeAt(id: id, status: s, detail: "", index: 0, offset: 0) }
                #expect(ManagedPermissions.viewerMaySend(.file(ask), p) == ok && ManagedPermissions.hostAcceptsFile(ask, p) == ok)
                #expect(ManagedPermissions.viewerAccepts(.file(says(0)), p) == ok && ManagedPermissions.hostMaySend(.file(says(0)), p) == ok)
                #expect(ManagedPermissions.hostMaySend(.file(says(11)), p), "the host can always say no")
                #expect(!ManagedPermissions.hostMaySend(.file(ask), p) && !ManagedPermissions.hostAcceptsFile(says(0), p))
            }
        }
    }

    /// `next`: what the session after the loss allows.
    @Test(arguments: [
        (true, nil, nil, true),
        (false, nil, nil, false),
        (true, CloudPermissions(control: false, clipboard: .toViewer, files: .toViewer, audio: false), CloudPermissions(control: false, clipboard: .toViewer, files: .toViewer, audio: false), true),
        (true, CloudPermissions.full, CloudPermissions(control: true, clipboard: .toHost, files: .both, audio: false), false),
        (true, CloudPermissions.full, CloudPermissions(control: true, clipboard: .both, files: .toHost, audio: false), false),
    ] as [(Bool, CloudPermissions?, CloudPermissions?, Bool)])
    func fromOneConnectionToTheNext(lost: Bool, first: CloudPermissions?, next: CloudPermissions?, goesOn: Bool) async throws {
        let there = PasteGoesOnTests.Sender([1_000_000]), events = FilesGoOnTests.Box([FilePaste.Event]())
        let paste = FilePaste(.viewer, limits: FileLimits()) { e in events.with { $0.append(e) } }
        paste.movesFor = 60
        there.stopsAfter = 300_000
        func session(_ p: CloudPermissions?) -> ViewerFiles {
            var o = ViewerFiles.Options(downloadDir: URL(fileURLWithPath: "/tmp/glide-none"), peer: "Gaming PC", permissions: p)
            o.paste = paste
            let v = ViewerFiles(o, send: { m, sent in there.handle(m); sent?() }, canSendBulk: { true })
            there.connect { [weak v] m in v?.handle(m) }
            v.identify(PasteGoesOnTests.me)
            v.handle(.caps(flags: FileMessage.capsClip | FileMessage.capsPasteResume, maxTotalBytes: 1 << 30, maxFiles: 100))
            return v
        }
        let v = session(first)
        there.announce(1)
        try await FilesGoOnTests.eventually("it is announced") { paste.current != nil }
        let l = try paste.listing(gen: paste.current!.gen, clip: 1).get()
        let got = PasteGoesOnTests.inBackground(paste.reader(l, item: 0)!)
        try await FilesGoOnTests.eventually("a part of it is there") { paste.progress.first?.done == 300_000 }
        there.cut()
        v.stop(lost: lost)
        there.stopsAfter = .max
        let w = session(next)
        if goesOn {
            #expect(try await PasteGoesOnTests.done(got).get() == there.files[0])
        } else {
            #expect(try await PasteGoesOnTests.failed(got) == .lost)
            #expect(there.all().allSatisfy { if case .clipFetch = $0 { false } else { true } })
        }
        w.stop()
    }
}

import AppKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// Clipboard sync when this Mac controls another computer (PROTOCOL.md §5).
@Suite struct ViewerClipboardTests {
    static let all = ClipboardData.capsText | ClipboardData.capsPNG | ClipboardData.capsPrivacy

    static let withSwitch = all | ClipboardData.capsSwitch

    @Test func theHelloSaysWhetherItIsOnAndThatItCanChange() {
        for on in [true, false] {
            let c = ViewerHello.caps(clipboard: on, files: true, udp: true)
            #expect(c.isSuperset(of: [.clipboardPrivacy, .clipboardSwitch]) && c.contains(.clipboard) == on)
        }
    }

    @Test func theOtherComputerIsToldOnlyWhatItDoesNotKnow() {
        var c = ViewerClipboard(on: true)
        c.hello(ViewerHello.caps(clipboard: true, files: true, udp: true))
        #expect(c.toTell() == nil, "nothing was negotiated yet")
        #expect(c.set(false, streaming: true) == .none)
        #expect(c.offered(formats: Self.withSwitch, maxBytes: 100) == nil)
        #expect(c.toTell() == false && c.toTell() == nil, "it changed since the hello")
        guard case .start = c.set(true, streaming: true) else { Issue.record("no reconnect needed"); return }
        #expect(c.toTell() == true && c.toTell() == nil)
        c.ended()
        #expect(c.set(false, streaming: false) == .none && c.toTell() == nil)

        // Off from the start.
        c.hello(ViewerHello.caps(clipboard: false, files: true, udp: true))
        #expect(c.offered(formats: Self.withSwitch, maxBytes: 100) == nil && c.toTell() == nil)
        #expect(c.checked(streaming: true, allowed: true) == false)
        guard case let .start(offer) = c.set(true, streaming: true) else { Issue.record("no reconnect needed"); return }
        #expect(offer.privacy && c.toTell() == true)

        // An older Glide isn't told.
        c.hello(ViewerHello.caps(clipboard: true, files: true, udp: true))
        #expect(c.offered(formats: Self.all, maxBytes: 100) != nil)
        #expect(c.set(false, streaming: true) == .stop && c.toTell() == nil)

        // A managed session without the clipboard: the hello asked for nothing.
        c.hello(ManagedPermissions.viewerCaps(ViewerHello.caps(clipboard: false, files: true, udp: true), .none))
        #expect(c.offered(formats: Self.withSwitch, maxBytes: 100) == nil && c.toTell() == nil)
    }

    @Test func theSettingFollowsTheConnection() {
        var c = ViewerClipboard(on: true)
        #expect(c.checked(streaming: false, allowed: true) == true)
        #expect(c.offered(formats: 7, maxBytes: 100) == nil, "an answer nobody asked for")
        c.hello(ViewerHello.caps(clipboard: true, files: true, udp: true))
        #expect(c.checked(streaming: true, allowed: true) == nil, "an older Glide has none")
        let offer = c.offered(formats: Self.all, maxBytes: .max)
        #expect(offer?.maxBytes == ClipboardData.maxBytes && offer?.privacy == true)
        #expect(c.checked(streaming: true, allowed: true) == true && c.checked(streaming: true, allowed: false) == nil)
        #expect(c.set(true, streaming: true) == .none)
        #expect(c.set(false, streaming: true) == .stop)
        #expect(c.checked(streaming: true, allowed: true) == false)
        #expect(c.set(true, streaming: true) == .start(offer!), "negotiated already")
        c.ended()
        #expect(c.set(false, streaming: false) == .none && c.set(true, streaming: false) == .none)
    }

    /// To an older Glide, which only looks at the hello.
    @Test func turningItOnReconnectsOnlyIfThisConnectionNeverAsked() {
        var c = ViewerClipboard(on: false)
        c.hello(ViewerHello.caps(clipboard: false, files: true, udp: true))
        #expect(c.checked(streaming: true, allowed: true) == false)
        #expect(c.set(true, streaming: true) == .reconnect)
        var old = ViewerClipboard(on: true)
        old.hello(ViewerHello.caps(clipboard: true, files: true, udp: true))
        #expect(old.set(false, streaming: true) == .none && old.set(true, streaming: true) == .none, "asked, and there is none")
    }

    @Test func settingsAndMenu() throws {
        let old = try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8))
        #expect(old.clipboard && !old.clipboardSecrets)
        let c = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(ViewerConfig(clipboard: false, clipboardSecrets: true)))
        #expect(!c.clipboard && c.clipboardSecrets)

        var m = SessionMenuState(computer: "PC", streaming: true)
        func item() -> SessionMenuItem? {
            SessionMenu.build(m).first { if case .command(.toggleClipboard, _, _, _) = $0 { return true } else { return false } }
        }
        #expect(item() == nil)
        m.clipboard = false
        #expect(item() == .command(.toggleClipboard, "Clipboard Sync"))
        m.clipboard = true
        m.control = false
        #expect(item() == .command(.toggleClipboard, "Clipboard Sync", checked: true), "a view-only session may still receive")
    }

    /// One end: a pasteboard of its own (never the user's), and what it sent and recorded.
    @MainActor final class End {
        let pasteboard = NSPasteboard.withUniqueName()
        var sync: ClipboardSync!
        var sent: [ClipboardData] = []
        var transfers: [String] = []
        /// What the other computer was told about copied files, and whether the session window has the keyboard.
        var files: [String] = []
        var keyboard = true
        var takesFiles = true
        /// What macOS says about this Mac's lock.
        var locked: Bool? = false

        init(_ peer: ClipboardSync.Peer, on: Bool = true, switches: Bool = false, privacy: Bool = true, secrets: Bool = false, send: Bool = true, receive: Bool = true) {
            pasteboard.clearContents()
            pasteboard.setString("copied before the session", forType: .string)
            sync = ClipboardSync(peer: peer, on: on, switches: switches, privacyNegotiated: privacy, syncConcealed: secrets, allowSend: send, allowReceive: receive,
                                 pasteboard: pasteboard) { [weak self] c in MainActor.assumeIsolated { self?.sent.append(c) } }
            sync.onTransfer = { [weak self] toHost, image, bytes in
                MainActor.assumeIsolated { self?.transfers.append("\(toHost ? "to host" : "to viewer") \(image ? "image" : "text") \(bytes)") }
            }
            sync.onFiles = { [weak self] urls in
                MainActor.assumeIsolated { self?.files.append(urls.map { $0.map(\.lastPathComponent).joined(separator: " ") } ?? "gone") }
            }
            sync.takesFiles = { [weak self] in MainActor.assumeIsolated { self?.takesFiles == true } }
            sync.mayAnnounceFiles = { [weak self] in MainActor.assumeIsolated { self?.keyboard == true } }
            sync.isLocked = { [weak self] in MainActor.assumeIsolated { self?.locked } }
            sync.start()
        }

        func copyFiles(_ names: String...) {
            pasteboard.clearContents()
            pasteboard.writeObjects(names.map { URL(fileURLWithPath: "/tmp/" + $0) as NSURL })
        }

        func copy(_ s: String, concealed: Bool = false) {
            let i = NSPasteboardItem()
            i.setString(s, forType: .string)
            if concealed { i.setData(Data(), forType: ClipboardPasteboard.concealedType) }
            pasteboard.clearContents()
            pasteboard.writeObjects([i])
        }

        func copyTIFF(concealed: Bool = false) throws {
            let rep = try #require(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 64, pixelsHigh: 64, bitsPerSample: 8, samplesPerPixel: 4,
                                                    hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
            pasteboard.clearContents()
            pasteboard.setData(try #require(rep.tiffRepresentation), forType: .tiff)
            if concealed { pasteboard.setData(Data(), forType: ClipboardPasteboard.concealedType) }
        }

        var text: String? { pasteboard.string(forType: .string) }

        func close() { sync.stop(); pasteboard.releaseGlobally() }
    }

    @MainActor static func wait(_ seconds: Double = 5, for f: () -> Bool) async throws -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while !f() {
            guard Date() < end else { return false }
            try await Task.sleep(for: .milliseconds(20))
        }
        return true
    }

    /// Long enough for two polls.
    @MainActor static func settle() async throws { try await Task.sleep(for: .milliseconds(700)) }

    @Test @MainActor func copiesBothWaysAndRecordsTheDirection() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        #expect(mac.sent.isEmpty, "what was there before stays here")
        mac.copy("from the Mac")
        #expect(try await Self.wait { mac.sent.count == 1 })
        #expect(mac.sent.first?.text == "from the Mac")

        mac.sync.apply(ClipboardData(seq: 1, text: "from the PC"))
        #expect(try await Self.wait { mac.pasteboard.string(forType: .string) == "from the PC" })
        try await Self.settle()
        #expect(mac.sent.count == 1, "never sent back")
        #expect(mac.transfers == ["to host text 12", "to viewer text 11"])
    }

    /// §5.1.
    @Test(arguments: [true, false]) @MainActor func formattedTextGoesWhereItIsTaken(controlled: Bool) async throws {
        let mac = End(controlled ? .viewer(id: 1) : .host(formats: Self.all | ClipboardData.capsFormatted, maxBytes: 1000), secrets: true)
        defer { mac.close() }
        try await Self.settle()
        func copy(_ s: String, html: String, concealed: Bool = false) {
            let i = NSPasteboardItem()
            i.setString(s, forType: .string)
            i.setData(Data(html.utf8), forType: .html)
            if concealed { i.setData(Data(), forType: ClipboardPasteboard.concealedType) }
            mac.pasteboard.clearContents()
            mac.pasteboard.writeObjects([i])
        }
        if controlled {
            copy("one", html: "<b>one</b>")
            #expect(try await Self.wait { mac.sent.count == 1 })
            #expect(mac.sent.last?.text == "one" && mac.sent.last?.html == nil, "an older viewer")
            mac.sync.viewerTakes(.max)
            try await Self.settle()
        } else {
            mac.copy("one")
            #expect(try await Self.wait { mac.sent.count == 1 })
        }
        copy("one", html: "<b onclick=x>one</b>")
        #expect(try await Self.wait { mac.sent.count == 2 })
        #expect(mac.sent.last?.text == "one" && mac.sent.last?.html == "<b>one</b>")
        copy("hunter2", html: "<b>hunter2</b>", concealed: true)
        #expect(try await Self.wait { mac.sent.count == 3 })
        #expect(mac.sent.last?.privacy == .concealed && mac.sent.last?.html == nil)
        mac.sync.apply(ClipboardData(seq: 1, text: "theirs", html: "<img src=http://x/><i>theirs</i>", rtf: Data("nonsense".utf8)))
        #expect(try await Self.wait { mac.text == "theirs" })
        let html = String(decoding: mac.pasteboard.data(forType: .html) ?? Data(), as: UTF8.self)
        #expect(html.contains("<i>theirs</i>") && !html.contains("http") && mac.pasteboard.data(forType: .rtf) == nil)
        try await Self.settle()
        #expect(mac.sent.count == 3, "never sent back")
    }

    /// Neither conversion can deliver until the main thread yields. Only the second copy is still there.
    @Test @MainActor func copyingTheSameRichTextDuringConversionSendsItOnce() async throws {
        let mac = End(.host(formats: Self.all | ClipboardData.capsFormatted, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        let rich = ClipboardData(seq: 1, text: "one", html: "<b>one</b>")
        func copy() {
            ClipboardPasteboard.write(rich, tiff: nil, to: mac.pasteboard)
            mac.sync.look()
        }
        copy()
        copy()
        #expect(try await Self.wait { mac.sent == [rich] })
        copy()  // a clipboard manager putting the same thing back after delivery
        try await Self.settle()
        mac.copy("next")
        mac.sync.look()
        #expect(mac.sent == [rich, ClipboardData(seq: 2, text: "next")])
    }

    @Test @MainActor func turningOffSecretsDuringImageConversionKeepsTheImageHere() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: ClipboardData.maxBytes), secrets: true)
        defer { mac.close() }
        try await Self.settle()
        mac.copy("old", concealed: true)
        mac.sync.look()
        try mac.copyTIFF(concealed: true)
        mac.sync.look()
        mac.sync.setSyncConcealed(false)
        #expect(try await Self.wait { mac.sent.count == 2 })
        #expect(mac.sent == [ClipboardData(seq: 1, text: "old", privacy: .concealed), ClipboardData(seq: 2, privacy: .clear)])
    }

    @Test(arguments: [true, false]) @MainActor func aNewLocalCopyWinsWhileIncomingContentIsPrepared(controlled: Bool) async throws {
        let mac = End(controlled ? .viewer(id: 1) : .host(formats: Self.all, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        mac.sync.apply(ClipboardData(seq: 1, text: "older", html: "<i>older</i>"))
        mac.copy("mine")  // before the main thread can apply the incoming copy
        #expect(try await Self.wait { mac.sent.map(\.text) == ["mine"] })
        #expect(mac.text == "mine" && mac.transfers.count == 1)

        // An earlier write by this session must not block the next incoming copy.
        mac.sync.apply(ClipboardData(seq: 2, text: "second"))
        mac.sync.apply(ClipboardData(seq: 3, text: "third"))
        #expect(try await Self.wait { mac.text == "third" })
        mac.sync.look()
        #expect(mac.transfers.count == 3 && mac.sent.count == 1)
    }

    @Test @MainActor func localCopyWhileTheChannelWaitsForMainWins() async throws {
        let mac = End(.viewer(id: 1))
        defer { mac.close() }
        try await Self.settle()
        // Hold the main queue until the host channel has submitted its incoming copy.
        func enqueue(_ sync: ClipboardSync) -> Bool {
            let submitted = DispatchSemaphore(value: 0)
            DispatchQueue.global().async {
                sync.apply(ClipboardData(seq: 1, text: "older"))
                submitted.signal()
            }
            return submitted.wait(timeout: .now() + 2) == .success
        }
        try #require(enqueue(mac.sync))
        mac.copy("mine")
        mac.sync.look()
        try await Self.settle()
        #expect(mac.text == "mine" && mac.sent.map(\.text) == ["mine"])
        try #require(enqueue(mac.sync))
        #expect(try await Self.wait { mac.text == "older" })
    }

    /// Whoever connects to a locked Mac doesn't get what was copied before the lock.
    @Test @MainActor func aNewSessionSendsNothingCopiedBefore() async throws {
        let mac = End(.viewer(id: 1))
        defer { mac.close() }
        try await Self.settle()
        #expect(mac.sent.isEmpty && mac.transfers.isEmpty)
        mac.copy("in the session")
        #expect(try await Self.wait { mac.sent.count == 1 })
        #expect(mac.sent.first?.text == "in the session")
    }

    @Test(arguments: [true, false]) @MainActor func aLockedMacSendsNothingCopiedOnIt(controlled: Bool) async throws {
        let mac = End(controlled ? .viewer(id: 1) : .host(formats: Self.all, maxBytes: 1000), secrets: true)
        defer { mac.close() }
        try await Self.settle()
        mac.copy("hunter2", concealed: true)
        #expect(try await Self.wait { mac.sent.count == 1 })
        mac.locked = true
        try await Self.settle()
        #expect(mac.sent.count == 1, "it is still on the clipboard")
        mac.copy("while locked")
        #expect(try await Self.wait { mac.sent.count == 2 })
        #expect(mac.sent.last?.privacy == .clear && mac.sent.last?.text == nil, "only that the secret is gone")
        mac.copy("the last")
        mac.copyFiles("a.txt")
        mac.copy("the last")
        try await Self.settle()
        mac.sync.apply(ClipboardData(seq: 1, text: "from there"))
        #expect(try await Self.wait { mac.text == "from there" }, "it still arrives")
        mac.copy("the last")
        try await Self.settle()
        mac.pasteboard.clearContents()
        try await Self.settle()
        mac.copy("the last")
        try await Self.settle()
        mac.locked = false
        try await Self.settle()
        #expect(mac.sent.count == 2 && mac.files.isEmpty, "not after unlocking either")
        mac.copy("the last")
        #expect(try await Self.wait { mac.sent.count == 3 })
        #expect(mac.sent.last?.text == "the last")
    }

    @Test @MainActor func filesAnnouncedBeforeTheLockStayUntilSomethingElseIsCopied() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        mac.copyFiles("a.txt")
        #expect(try await Self.wait { mac.files == ["a.txt"] })
        mac.locked = true
        try await Self.settle()
        #expect(mac.files == ["a.txt"])
        mac.copyFiles("b.txt")
        #expect(try await Self.wait { mac.files == ["a.txt", "gone"] })
        mac.locked = false
        try await Self.settle()
        #expect(mac.files == ["a.txt", "gone"])
    }

    @Test @MainActor func aMacThatDoesNotSayWhetherItIsLockedIsAskedAgain() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        mac.locked = nil
        mac.copy("soon")
        try await Self.settle()
        #expect(mac.sent.isEmpty)
        mac.locked = false
        #expect(try await Self.wait { mac.sent.count == 1 })
        // It locks once the copy was read.
        var asked = 0
        let pasteboard = mac.pasteboard, before = pasteboard.changeCount
        mac.sync.isLocked = {
            guard pasteboard.changeCount != before else { return false }
            asked += 1
            return asked > 1
        }
        mac.copy("on its way")
        try await Self.settle()
        #expect(asked > 1 && mac.sent.count == 1)
    }

    @Test @MainActor func respectsWhatTheOtherComputerTakes() async throws {
        let mac = End(.host(formats: ClipboardData.capsPNG, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        mac.copy("text")
        try await Self.settle()
        #expect(mac.sent.isEmpty)

        let small = End(.host(formats: Self.all, maxBytes: 4))
        defer { small.close() }
        try await Self.settle()
        small.copy("12345")
        try await Self.settle()
        #expect(small.sent.isEmpty, "never cut short")
        small.copy("1234")
        #expect(try await Self.wait { small.sent.count == 1 })
    }

    @Test @MainActor func aManagedSessionMayAllowOneDirection() async throws {
        let receives = End(.host(formats: Self.all, maxBytes: 1000), send: false)
        let sends = End(.host(formats: Self.all, maxBytes: 1000), receive: false)
        defer { receives.close(); sends.close() }
        try await Self.settle()
        for e in [receives, sends] { e.copy("mine") }
        #expect(try await Self.wait { sends.sent.count == 1 })
        for e in [receives, sends] { e.sync.apply(ClipboardData(seq: 1, text: "theirs")) }
        #expect(try await Self.wait { receives.pasteboard.string(forType: .string) == "theirs" })
        try await Self.settle()
        #expect(receives.sent.isEmpty && sends.pasteboard.string(forType: .string) == "mine")
    }

    @Test @MainActor func copiedFilesAreAnnouncedWhileTheWindowHasTheKeyboard() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000))
        defer { mac.close() }
        try await Self.settle()
        mac.copyFiles("a.txt", "b.txt")
        #expect(try await Self.wait { mac.files == ["a.txt b.txt"] })
        mac.copy("text")
        #expect(try await Self.wait { mac.sent.count == 1 })
        #expect(mac.files == ["a.txt b.txt", "gone"])

        // Another window is in front.
        mac.keyboard = false
        mac.copyFiles("secret.txt")
        try await Self.settle()
        #expect(mac.files.count == 2)
        mac.keyboard = true
        mac.sync.look()  // the window got the keyboard: before the next key goes out
        #expect(mac.files.last == "secret.txt" && mac.files.count == 3)

        // Copied while away, and replaced before the user came back.
        mac.keyboard = false
        mac.copyFiles("private.txt")
        #expect(try await Self.wait { mac.files.last == "gone" })
        mac.copy("other")
        mac.keyboard = true
        try await Self.settle()
        #expect(mac.files == ["a.txt b.txt", "gone", "secret.txt", "gone"])
        #expect(mac.sent.map(\.text) == ["text", "other"], "a path is never sent as text")
    }

    @Test @MainActor func copiedFilesAreWithdrawnWhenSyncEndsAndWhenThePCsContentArrives() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000)), older = End(.host(formats: Self.all, maxBytes: 1000))
        defer { mac.close(); older.close() }
        older.takesFiles = false
        try await Self.settle()
        for e in [mac, older] { e.copyFiles("a.txt") }
        #expect(try await Self.wait { mac.files == ["a.txt"] })
        mac.sync.apply(ClipboardData(seq: 1, text: "from the PC"))
        #expect(try await Self.wait { mac.files == ["a.txt", "gone"] })
        mac.copyFiles("b.txt")
        #expect(try await Self.wait { mac.files.last == "b.txt" })
        mac.sync.stop()
        #expect(try await Self.wait { mac.files.last == "gone" })
        #expect(older.files.isEmpty && older.sent.isEmpty)
    }

    // MARK: On and off during a session (`ClipboardSwitch`), and secrets

    @Test @MainActor func theViewerTurnsThisMacsClipboardOffAndOn() async throws {
        let mac = End(.viewer(id: 1), switches: true)
        defer { mac.close() }
        try await Self.settle()
        mac.copy("one")
        #expect(try await Self.wait { mac.sent.count == 1 })
        #expect(mac.sync.turn(on: false) && !mac.sync.turn(on: false))
        mac.copy("two")
        mac.copyFiles("a.txt")
        mac.sync.apply(ClipboardData(seq: 1, text: "too late"))
        try await Self.settle()
        mac.copy("three")
        try await Self.settle()
        #expect(mac.sent.count == 1 && mac.files.isEmpty && mac.text == "three")

        #expect(mac.sync.turn(on: true))
        try await Self.settle()
        #expect(mac.sent.count == 1, "what was copied meanwhile stays here")
        mac.copy("one")
        #expect(try await Self.wait { mac.sent.count == 2 })
        #expect(mac.sent.last?.text == "one", "the same as before the off")
        mac.sync.apply(ClipboardData(seq: 2, text: "from the viewer"))
        #expect(try await Self.wait { mac.text == "from the viewer" })
        #expect(mac.transfers.count == 3, "only what was really sent and applied")
    }

    @Test @MainActor func offFromTheStart() async throws {
        let mac = End(.viewer(id: 1), on: false, switches: true)
        defer { mac.close() }
        try await Self.settle()
        mac.copy("mine")
        mac.sync.apply(ClipboardData(seq: 1, text: "theirs"))
        try await Self.settle()
        #expect(mac.sent.isEmpty && mac.text == "mine")
        #expect(mac.sync.turn(on: true))
        try await Self.settle()
        mac.copy("now")
        #expect(try await Self.wait { mac.sent.map(\.text) == ["now"] })
    }

    /// An image is converted before it goes out, and what arrives is prepared before it is applied.
    @Test @MainActor func whatWaitsWhenSyncGoesOffNeverGoesOut() async throws {
        let mac = End(.viewer(id: 1), switches: true)
        defer { mac.close() }
        try await Self.settle()
        try mac.copyTIFF()
        mac.sync.look()
        #expect(mac.sync.turn(on: false) && mac.sync.turn(on: true), "off and soon on again")
        try await Self.settle()
        #expect(mac.sent.isEmpty && mac.transfers.isEmpty)

        mac.sync.apply(ClipboardData(seq: 1, text: "on its way"))
        #expect(mac.sync.turn(on: false) && mac.sync.turn(on: true))
        try await Self.settle()
        #expect(mac.text == nil && mac.transfers.isEmpty)
    }

    /// The other computer must not keep a secret that something here replaced, also if that isn't sent.
    @Test @MainActor func aReplacedSecretGoesFromTheOtherComputerToo() async throws {
        let image = { (e: End) in
            e.pasteboard.clearContents()
            e.pasteboard.setData(Data([0x89, 0x50, 0x4E, 0x47]), forType: .png)
        }
        let replace: [(String, UInt32, (End) -> Void)] = [
            ("another secret, and they are no longer sent", Self.all, { $0.sync.setSyncConcealed(false); $0.copy("other", concealed: true) }),
            ("too large", Self.all, { $0.copy(String(repeating: "x", count: 101)) }),
            ("an image that the other computer doesn't take", Self.all & ~ClipboardData.capsPNG, image),
            ("nothing that Glide can read", Self.all, { e in
                e.pasteboard.clearContents()
                e.pasteboard.setData(Data([1]), forType: NSPasteboard.PasteboardType("org.example.glide-test"))
            }),
            ("sync went off, to an older Glide", Self.all, { $0.sync.stop() }),
        ]
        for (what, formats, replace) in replace {
            for secret in [true, false] {
                let e = End(.host(formats: formats, maxBytes: 100), secrets: true)
                defer { e.close() }
                try await Self.settle()
                e.copy("hunter2", concealed: secret)
                #expect(try await Self.wait { e.sent.count == 1 })
                replace(e)
                try await Self.settle()
                #expect(e.sent.dropFirst().map(\.privacy) == (secret ? [.clear] : []), "\(what), secret: \(secret)")
            }
        }

        // The same secret copied again is new after a clear, and not a replacement before one.
        let again = End(.viewer(id: 1), secrets: true)
        defer { again.close() }
        try await Self.settle()
        for _ in 0..<2 {
            again.copy("hunter2", concealed: true)
            try await Self.settle()
        }
        #expect(again.sent.map(\.privacy) == [.concealed])
        again.copyFiles("a.txt")
        #expect(try await Self.wait { again.files == ["a.txt"] })
        #expect(again.sent.map(\.privacy) == [.concealed, .clear])
        again.copy("hunter2", concealed: true)
        #expect(try await Self.wait { again.sent.count == 3 })
        #expect(again.sent.last?.text == "hunter2")

        // Their own copy replaced it there.
        again.sync.apply(ClipboardData(seq: 1, text: "theirs"))
        #expect(try await Self.wait { again.text == "theirs" })
        again.copyFiles("b.txt")
        #expect(try await Self.wait { again.files.last == "b.txt" })
        #expect(again.sent.count == 3)
    }

    /// The other computer removes it itself when the switch reaches it. One that is on again by then
    /// may still have got the secret.
    @Test @MainActor func aSecretAndTheSwitch() async throws {
        let host = End(.viewer(id: 1), switches: true, secrets: true)
        let viewer = End(.host(formats: Self.withSwitch, maxBytes: 100), secrets: true)
        defer { host.close(); viewer.close() }
        try await Self.settle()
        for e in [host, viewer] { e.copy("hunter2", concealed: true) }
        #expect(try await Self.wait { host.sent.count == 1 && viewer.sent.count == 1 })
        viewer.sync.stop()
        #expect(host.sync.turn(on: false))
        host.copy("mine")
        try await Self.settle()
        #expect(host.sent.count == 1 && viewer.sent.count == 1, "nothing goes out while it is off")
        #expect(host.sync.turn(on: true))
        #expect(try await Self.wait { host.sent.count == 2 })
        #expect(host.sent.last?.privacy == .clear)
        try await Self.settle()
        #expect(host.sent.count == 2)
    }

    /// The viewer's sync went off: nobody can read the files copied before (§6.7).
    @Test func copiedFilesAreForgotten() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("a.txt")
        try Data("content".utf8).write(to: file)
        let host = FileClipHost(limits: FileLimits())
        let sent = Messages()
        host.send = { m, _ in sent.add(m) }
        host.canSendBulk = { false }  // the fetch stays open
        host.announce([file])
        host.handle(.clipList(clip: 1))
        host.handle(.clipFetch(id: 0xC000_0001, clip: 1, first: 0))
        host.listingSent(1)
        host.revoke()
        host.handle(.clipList(clip: 1))
        host.queue.sync {}
        let ends = sent.all.compactMap { m -> UInt8? in if case let .cancel(_, reason, _) = m { return reason } else { return nil } }
        #expect(ends == [FileStatus.cancelled])
        guard case let .clipListing(1, status, _, _, _)? = sent.all.last else { Issue.record("\(sent.all)"); return }
        #expect(status == FileStatus.nothing)
    }

    /// A protected screen in one session holds every other session's clipboard too, even when it comes and
    /// goes between polls (PROTOCOL.md §10.5).
    @Test @MainActor func aProtectedScreenInOneSessionHoldsEverySessionsClipboard() async throws {
        final class Token {}
        let owner = Token()
        let token = ObjectIdentifier(owner)
        let host = End(.viewer(id: 1), switches: true, secrets: true)
        let viewer = End(.host(formats: Self.withSwitch, maxBytes: 100), secrets: true)
        defer { _ = owner; SessionTurns.shared.forget(id: token); host.close(); viewer.close() }
        for e in [host, viewer] {
            e.sync.isLocked = { SessionTurns.isAnyProtected ? true : false }
            e.sync.isLockedMeanwhile = { SessionTurns.isAnyProtected ? true : false }
        }
        try await Self.settle()

        // Copied right before a protected screen appears, before the next 4 Hz poll: `lookAll` runs once
        // `isAnyProtected` is already true, so it stays here.
        for e in [host, viewer] { e.copy("just before") }
        SessionTurns.shared.set(id: token, shown: true, holds: true, keys: true)
        #expect(SessionTurns.isAnyProtected)
        #expect(ClipboardSync.lockAnswer() == true)

        // Copied while protected, and the protected screen ends right away before the next poll:
        // `lookAll` runs before `isAnyProtected` clears, so nothing leaks afterwards either.
        for e in [host, viewer] { e.copy("while protected") }
        SessionTurns.shared.forget(id: token)
        #expect(!SessionTurns.isAnyProtected)
        try await Self.settle()
        #expect(host.sent.isEmpty && viewer.sent.isEmpty)

        // Copies after the protected screen is gone sync normally again.
        for e in [host, viewer] { e.copy("after") }
        #expect(try await Self.wait { host.sent.count == 1 && viewer.sent.count == 1 })
        #expect(host.sent.last?.text == "after" && viewer.sent.last?.text == "after")
    }

    final class Messages: @unchecked Sendable {
        private let lock = NSLock()
        private var list: [FileMessage] = []
        var all: [FileMessage] { lock.withLock { list } }
        func add(_ m: FileMessage) { lock.withLock { list.append(m) } }
    }
}

/// Quitting clears every session's received secrets and promised files, even on named
/// pasteboards. Only tests that hold these items need to run one at a time.
@Suite(.serialized) struct ClipboardHolderTests {
    typealias End = ViewerClipboardTests.End

    @Test @MainActor func passwordsStayHereUnlessTurnedOn() async throws {
        let mac = End(.host(formats: ViewerClipboardTests.all, maxBytes: 1000))
        let on = End(.host(formats: ViewerClipboardTests.all, maxBytes: 1000), secrets: true)
        let olderPC = End(.host(formats: ViewerClipboardTests.all & ~ClipboardData.capsPrivacy, maxBytes: 1000), privacy: false, secrets: true)
        defer { mac.close(); on.close(); olderPC.close() }
        try await ViewerClipboardTests.settle()
        for e in [mac, on, olderPC] { e.copy("hunter2", concealed: true) }
        #expect(try await ViewerClipboardTests.wait { on.sent.count == 1 })
        #expect(on.sent.first?.privacy == .concealed)
        try await ViewerClipboardTests.settle()
        #expect(mac.sent.isEmpty && olderPC.sent.isEmpty)

        mac.sync.apply(ClipboardData(seq: 1, text: "secret", privacy: .concealed))
        #expect(try await ViewerClipboardTests.wait { mac.pasteboard.string(forType: .string) == "secret" })
        #expect(mac.pasteboard.types?.contains(ClipboardPasteboard.concealedType) == true)
    }

    @Test @MainActor func aSecretDoesNotOutliveTheSync() async throws {
        func withSecret(_ peer: ClipboardSync.Peer) async throws -> End {
            let e = End(peer, switches: true)
            try await ViewerClipboardTests.settle()
            e.sync.apply(ClipboardData(seq: 1, text: "secret", privacy: .concealed))
            #expect(try await ViewerClipboardTests.wait { e.text == "secret" })
            return e
        }
        let host = ViewerClipboardTests.all | ClipboardData.capsSwitch
        // The viewer turned it off, the session ended (from either end), Glide quits.
        let off = try await withSecret(.viewer(id: 1))
        #expect(off.sync.turn(on: false))
        #expect(try await ViewerClipboardTests.wait { off.text == nil })
        for peer in [ClipboardSync.Peer.viewer(id: 2), .host(formats: host, maxBytes: 1000)] {
            let e = try await withSecret(peer)
            e.sync.stop()
            #expect(e.text == nil)
            e.pasteboard.releaseGlobally()
        }
        let quits = try await withSecret(.viewer(id: 3))
        ClipboardSync.removeSecrets()
        #expect(quits.text == nil)
        try await ViewerClipboardTests.settle()
        #expect(quits.sent.isEmpty, "and that is no clear for the other computer")

        // Ordinary content stays, and what was copied over the secret is not Glide's.
        let replaced = try await withSecret(.viewer(id: 4))
        replaced.copy("mine")
        replaced.sync.stop()
        #expect(replaced.text == "mine")
        quits.sync.apply(ClipboardData(seq: 2, text: "ordinary"))
        #expect(try await ViewerClipboardTests.wait { quits.text == "ordinary" })
        quits.sync.stop()
        #expect(quits.text == "ordinary")
        for e in [off, quits, replaced] { e.close() }
    }
}

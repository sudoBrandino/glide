import AppKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

/// Clipboard sync when this Mac controls another computer (PROTOCOL.md §5).
@Suite struct ViewerClipboardTests {
    static let all = ClipboardData.capsText | ClipboardData.capsPNG | ClipboardData.capsPrivacy

    @Test func asksOnlyWhileItIsOn() {
        #expect(ViewerHello.caps(clipboard: true, files: true, udp: true).isSuperset(of: [.clipboard, .clipboardPrivacy]))
        #expect(ViewerHello.caps(clipboard: false, files: true, udp: true).isDisjoint(with: [.clipboard, .clipboardPrivacy]))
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

        init(_ peer: ClipboardSync.Peer, privacy: Bool = true, secrets: Bool = false, send: Bool = true, receive: Bool = true) {
            pasteboard.clearContents()
            pasteboard.setString("copied before the session", forType: .string)
            sync = ClipboardSync(peer: peer, privacyNegotiated: privacy, syncConcealed: secrets, allowSend: send, allowReceive: receive,
                                 pasteboard: pasteboard) { [weak self] c in MainActor.assumeIsolated { self?.sent.append(c) } }
            sync.onTransfer = { [weak self] toHost, image, bytes in
                MainActor.assumeIsolated { self?.transfers.append("\(toHost ? "to host" : "to viewer") \(image ? "image" : "text") \(bytes)") }
            }
            sync.start()
        }

        func copy(_ s: String, concealed: Bool = false) {
            let i = NSPasteboardItem()
            i.setString(s, forType: .string)
            if concealed { i.setData(Data(), forType: ClipboardPasteboard.concealedType) }
            pasteboard.clearContents()
            pasteboard.writeObjects([i])
        }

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

    @Test @MainActor func passwordsStayHereUnlessTurnedOn() async throws {
        let mac = End(.host(formats: Self.all, maxBytes: 1000))
        let on = End(.host(formats: Self.all, maxBytes: 1000), secrets: true)
        let olderPC = End(.host(formats: Self.all & ~ClipboardData.capsPrivacy, maxBytes: 1000), privacy: false, secrets: true)
        defer { mac.close(); on.close(); olderPC.close() }
        try await Self.settle()
        for e in [mac, on, olderPC] { e.copy("hunter2", concealed: true) }
        #expect(try await Self.wait { on.sent.count == 1 })
        #expect(on.sent.first?.privacy == .concealed)
        try await Self.settle()
        #expect(mac.sent.isEmpty && olderPC.sent.isEmpty)

        mac.sync.apply(ClipboardData(seq: 1, text: "secret", privacy: .concealed))
        #expect(try await Self.wait { mac.pasteboard.string(forType: .string) == "secret" })
        #expect(mac.pasteboard.types?.contains(ClipboardPasteboard.concealedType) == true)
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
}

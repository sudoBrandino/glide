import CryptoKit
import GlideCore
import XCTest
@testable import GlideKit

final class PairingTests: XCTestCase {
    func testPairsAndShowsAPicture() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host)
        XCTAssertTrue(until(10) { c.state.pairing != nil }, host.log)
        let prompt = try XCTUnwrap(c.state.pairing)
        XCTAssertTrue(host.log.contains("code \(prompt.code)"), "both sides show the same code")
        XCTAssertFalse(c.log.contains { $0.hasPrefix("viewer handshake v") }, "no success diagnostic until pairing finishes")
        c.link.networkChanged(online: true)
        c.link.enterBackground()
        c.link.confirmPairing(true, for: prompt)
        c.link.queue.sync {}
        XCTAssertEqual(c.state.pairing, prompt, "a delayed tap cannot approve a hidden prompt")
        c.link.enterForeground()
        c.link.queue.sync {}
        XCTAssertEqual(c.state.pairing, prompt)
        XCTAssertEqual(c.frames, 0, "nothing is decoded before the pairing")
        XCTAssertNil(try c.store.load().pinnedKey(for: c.target), "nothing is pinned before the user agreed")
        let old = PairingPrompt(code: prompt.code, theirs: prompt.theirs, ours: prompt.ours)
        c.link.confirmPairing(true, for: old)
        c.link.queue.sync {}
        XCTAssertEqual(c.state.pairing, prompt, "even identical digits from a different attempt can't confirm this one")
        c.link.confirmPairing(true, for: prompt)
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.frames > 5 }, host.log)
        XCTAssertEqual(c.state.hostName, "Test host")
        XCTAssertEqual(c.log.filter { $0.hasPrefix("viewer handshake v") }, ["viewer handshake v3"])
        XCTAssertTrue(until(5) { c.state.host == .mac && c.state.displays != nil && c.state.soundOffered })
        XCTAssertFalse(c.state.overlay.card.isVisible)
        XCTAssertNotNil(try c.store.load().pinnedKey(for: c.target))
        XCTAssertTrue(until(2) { c.cursors.contains { if case .shape = $0 { return true }; return false } })
        // 1179x2556 upright: landscape, two thirds; a 5120 pixel wide display then gets all pixels.
        XCTAssertTrue(host.log.contains("view=1704x786"), host.log)
    }

    /// A PC's administrator prompts and lock screen are only for the Mac so far, also in a build that has them.
    func testAsksForNoProtectedScreens() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        XCTAssertTrue(Client(host).pair(), host.log)
        let said = try XCTUnwrap(host.log.components(separatedBy: "caps=0b").dropFirst().first?.prefix { "01".contains($0) })
        let caps = CodecCaps(rawValue: try XCTUnwrap(UInt32(said, radix: 2)))
        XCTAssertFalse(caps.contains(.secureScreens))
        XCTAssertTrue(caps.contains(.hostState), "it says that such a screen is up: \(said)")
    }

    func testDeclinedHere() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host)
        XCTAssertTrue(until(10) { c.state.pairing != nil })
        c.link.confirmPairing(false, for: try XCTUnwrap(c.state.pairing))
        XCTAssertTrue(until(5) { c.state.phase == .stopped })
        XCTAssertEqual(c.state.overlay.card.detail, "Pairing cancelled on this iPhone.")
        XCTAssertNil(try c.store.load().pinnedKey(for: c.target))
        XCTAssertTrue(until(5) { host.log.contains("the viewer declined the code") })
        XCTAssertEqual(c.frames, 0)
    }

    func testDeclinedThere() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "no"])
        let c = Client(host)
        XCTAssertTrue(until(10) { c.state.pairing != nil })
        c.link.confirmPairing(true, for: try XCTUnwrap(c.state.pairing))
        XCTAssertTrue(until(5) { c.state.phase == .stopped }, "\(c.state)")
        XCTAssertNil(try c.store.load().pinnedKey(for: c.target))
    }

    func testPairingInterruptedByTheBackground() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host)
        guard until(10, { c.state.pairing != nil }) else { return XCTFail(host.log) }
        let interrupted = try XCTUnwrap(c.state.pairing)
        c.link.enterBackground()
        c.link.leaveNow {}
        guard until(5, { c.state.phase == .paused && host.log.contains("session ended") }) else { return XCTFail(host.log) }
        XCTAssertNil(c.state.pairing)

        c.link.enterForeground()
        guard until(10, { c.state.pairing != nil }) else { return XCTFail(host.log) }
        let resumed = try XCTUnwrap(c.state.pairing)
        XCTAssertNotEqual(resumed.id, interrupted.id)
        c.link.confirmPairing(true, for: interrupted)
        c.link.queue.sync {}
        XCTAssertEqual(c.state.pairing, resumed)
        XCTAssertEqual(c.state.pairing?.waiting, false)
        XCTAssertNil(try c.store.load().pinnedKey(for: c.target))
        XCTAssertFalse(c.phases.contains(.streaming))
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertNotNil(try c.store.load().pinnedKey(for: c.target))
    }

    func testCannotStartIfThePairingCannotBeSaved() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let store = ComputerStore(directory: host.folder)
        let c = Client(host, store: store)
        guard until(10, { c.state.pairing != nil }) else { return XCTFail(host.log) }
        // The saved computers became unreadable while the code was on screen.
        let broken = Data("{".utf8)
        try broken.write(to: store.url)
        c.link.confirmPairing(true, for: try XCTUnwrap(c.state.pairing))
        XCTAssertTrue(until(5) { c.state.phase == .stopped && host.log.contains("session ended") }, host.log)
        XCTAssertTrue(c.state.overlay.card.detail.contains("couldn't be saved"), c.state.overlay.card.detail)
        XCTAssertNil(c.state.pairing)
        XCTAssertEqual(try Data(contentsOf: store.url), broken)
        XCTAssertFalse(c.phases.contains(.streaming))
        XCTAssertFalse(host.log.contains("ClientHello"), host.log)
    }

    func testOpenPromptCannotReplaceAnotherWindowsPairing() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host)
        guard until(10, { c.state.pairing != nil }) else { return XCTFail(host.log) }
        let prompt = try XCTUnwrap(c.state.pairing)
        let other = Data(repeating: 7, count: 32)
        XCTAssertNil(c.store.update { $0.pin(c.target, key: other, name: "Desk", at: Date()) })
        c.link.confirmPairing(true, for: prompt)
        c.link.queue.sync {}
        XCTAssertEqual(c.state.phase, .stopped)
        c.link.pairAnew()
        c.link.queue.sync {}
        XCTAssertEqual(try c.store.load().pinnedKey(for: c.target), other)
        XCTAssertFalse(c.phases.contains(.streaming))
    }

    func testPairingClosed() throws {
        let host = try MockHost()
        let c = Client(host)
        XCTAssertTrue(until(10) { if case .retrying = c.state.overlay.card { return true }; return false })
        XCTAssertTrue(c.state.overlay.card.detail.contains("isn't accepting pairing"), c.state.overlay.card.detail)
        XCTAssertEqual(c.state.trouble, .pairingClosed)
        XCTAssertNil(c.state.pairing)
        host.stop()
        try host.run(["--pair", "60", "--pair-confirm", "yes"])
        XCTAssertTrue(until(12) { c.state.pairing != nil }, "Glide retries while the user starts pairing there")
        XCTAssertNil(c.state.trouble)
        XCTAssertNil(try c.store.load().pinnedKey(for: c.target))
        c.link.confirmPairing(true, for: try XCTUnwrap(c.state.pairing))
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.frames > 0 }, host.log)
    }

    func testChangedKeyStops() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let me = Curve25519.KeyAgreement.PrivateKey()
        let first = Client(host, identity: me)
        XCTAssertTrue(first.pair())
        let old = try XCTUnwrap(first.store.load().pinnedKey(for: first.target))
        first.link.close()
        host.stop()
        try FileManager.default.removeItem(at: host.folder.appendingPathComponent("key"))
        try host.run()
        let c = Client(host, identity: me, store: first.store)
        XCTAssertTrue(until(10) { c.state.phase == .stopped }, host.log)
        XCTAssertTrue(c.state.keyChanged)
        c.link.networkChanged(online: true)
        c.link.enterBackground()
        c.link.enterForeground()
        c.link.queue.sync {}
        XCTAssertEqual(c.state.phase, .stopped)
        XCTAssertNil(c.state.pairing, "it never offers to pair with the other key by itself")
        XCTAssertEqual(try c.store.load().pinnedKey(for: c.target), old, "the old key stays until the user says so")
        c.link.pairAnew()
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertFalse(c.state.keyChanged)
        XCTAssertNotEqual(try XCTUnwrap(c.store.load().pinnedKey(for: c.target)), old)
    }

    func testForgottenThereStillNeedsTheSameKey() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let me = Curve25519.KeyAgreement.PrivateKey()
        let first = Client(host, identity: me)
        XCTAssertTrue(first.pair())
        let pin = try XCTUnwrap(first.store.load().pinnedKey(for: first.target))
        XCTAssertNil(first.store.update { $0.setIPadDisplay(.whole, for: pin) })
        first.link.close()
        host.stop()
        try FileManager.default.removeItem(at: host.folder.appendingPathComponent("paired.json"))
        try host.run()
        let c = Client(host, identity: me, store: first.store)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertEqual(try c.store.load().pinnedHosts[c.target.pinKey]?.ipadDisplay, .whole)
    }
}

/// An address without a port. These need the three systems' own ports.
final class PortTests: XCTestCase {
    func testAnnouncedPortKeepsTheOriginalPinKey() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let target = try XCTUnwrap(ViewerTarget.parse("127.0.0.1"))
        let c = Client(host, target: target, announcedPort: host.port)
        XCTAssertTrue(c.pair(), host.log)
        let saved = try c.store.load()
        XCTAssertEqual(saved.pinnedHosts[target.pinKey]?.port, host.port)
        XCTAssertNil(saved.pinnedKey(for: target.dialed(host.port)))
    }

    func testFindsThePort() throws {
        // The tests run next to each other, also in other folders on this computer: an address of their own.
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--host-type", "linux"], port: ViewerTarget.linuxDefaultPort, bind: "127.0.7.22")
        let open = try XCTUnwrap(ViewerTarget.parse("127.0.7.22"))
        let c = Client(host, target: open)
        XCTAssertTrue(until(10) { c.state.pairing != nil }, "\(c.state)")
        XCTAssertEqual(c.state.host, .linux, "its port says so, before the digits are there")
        c.link.confirmPairing(true, for: try XCTUnwrap(c.state.pairing))
        XCTAssertTrue(until(10) { c.state.phase == .streaming })
        XCTAssertEqual(try c.store.load().pinnedHosts[open.pinKey]?.port, 7422)
        c.link.reconnect()
        XCTAssertTrue(until(10) { c.phases.filter { $0 == .streaming }.count == 2 }, host.log)
    }

    func testNobodyThere() throws {
        let host = try MockHost()
        let c = Client(host, target: ViewerTarget.parse("127.0.7.23"))
        XCTAssertTrue(until(5) { c.state.trouble == .refused }, "\(c.state)")
        XCTAssertFalse(c.state.overlay.card.detail.contains("7421 "), c.state.overlay.card.detail)
    }
}

final class SessionTests: XCTestCase {
    private func session(_ options: [String] = []) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"] + options)
        let c = Client(host)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.caps.contains(.scroll) && c.state.displays != nil && c.state.clipboard }, "\(c.state)")
        return (host, c)
    }

    func testSoundAsOpus() throws {
        let (host, c) = try session(["--opus"])
        XCTAssertTrue(until(5) { c.heard.contains("opus 320") }, "\(c.heard) \(host.log)")
        XCTAssertTrue(host.log.contains("AudioCodec 2"), host.log)
        XCTAssertFalse(host.log.contains("microphone"), "this app has none to offer")
    }

    /// The host mustn't send what couldn't be played.
    func testNoOpusWithoutADecoder() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--opus"])
        let c = Client(host, opus: false)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.heard.contains("pcmS16 1920") }, host.log)
        XCTAssertFalse(host.log.contains("Opus"), host.log)
    }

    func testPowerLimitAtConnectionAndWhileStreaming() throws {
        let suite = "glide-power-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(60, forKey: SessionPreferences.frameRateKey)
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        // A 120 Hz display with a saved 60 fps limit should return to 60, even after a power change.
        let c = Client(host, preferences: SessionPreferences(isPad: false, defaults: defaults))
        c.link.setSavingPower(true)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(host.log.contains("mode=0 max_fps=30"), host.log)
        XCTAssertTrue(until(3) { c.stats?.maxFps == 30 })
        c.link.setSavingPower(false)
        c.link.setSavingPower(false)
        XCTAssertTrue(until(3) { c.stats?.maxFps == 60 && host.log.contains("SetMode mode=0 bitrate=0 max_fps=60") }, host.log)
        c.link.setSavingPower(true)
        XCTAssertTrue(until(3) { host.log.contains("SetMode mode=0 bitrate=0 max_fps=30") }, host.log)
        XCTAssertEqual(host.log.components(separatedBy: "SetMode mode=").count - 1, 2)
        XCTAssertEqual(c.phases.filter { $0 == .streaming }.count, 1)
    }

    func testPowerChangesWhileHiddenWaitForTheWindow() throws {
        let (host, c) = try session()
        c.link.enterBackground()
        c.link.setSavingPower(true)
        c.link.setSavingPower(false)
        c.link.setSavingPower(true)
        c.link.enterForeground()
        XCTAssertTrue(until(3) { c.stats?.maxFps == 30 && host.log.contains("SetMode mode=0 bitrate=0 max_fps=30") }, host.log)
        XCTAssertEqual(host.log.components(separatedBy: "SetMode mode=").count - 1, 1)
    }

    func testInputArrives() throws {
        let (host, c) = try session()
        let ui = SessionControls(mode: .direct)
        ui.host = .mac
        ui.send = { c.link.send($0) }
        ui.setContent(CGSize(width: 1920, height: 1080))
        ui.setBounds(CGRect(x: 0, y: 0, width: 960, height: 540))
        ui.began([.init(id: 1, point: CGPoint(x: 480, y: 135))], 10)
        ui.ended([1], 10.05)
        XCTAssertEqual(ui.type("A"), [])
        ui.wheel(dx: 0, dy: 48, precise: true)
        XCTAssertTrue(until(5) { host.log.contains("Scroll precise") }, host.log)
        for want in ["MouseMove x=0.5000 y=0.2500", "MouseButton L down", "MouseButton L up", "Key usage=0xE1 down", "Key usage=0x04 down",
                     "Key usage=0x04 up", "Key usage=0xE1 up", "Scroll precise dx=+0.000 dy=+1.000"] {
            XCTAssertTrue(host.log.contains(want), want)
        }
        XCTAssertTrue(c.state.caps.contains(.text))
        ui.takesText = true
        XCTAssertEqual(ui.type("ßé字👩‍💻"), [])
        XCTAssertTrue(until(5) { host.log.contains("Text 'ßé字👩\\u200d💻'") }, host.log)
    }

    func testPasteAndCopy() throws {
        let (host, c) = try session(["--clip-on-copy", "from there"])
        XCTAssertFalse(host.log.contains("ClipboardSwitch"))
        c.link.paste("one\r\ntwo ß 字")
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
        let log = host.log
        let on = try XCTUnwrap(log.range(of: "ClipboardSwitch on")), text = try XCTUnwrap(log.range(of: #"'one\ntwo ß 字'"#)),
            v = try XCTUnwrap(log.range(of: "Key usage=0x19 down")), off = try XCTUnwrap(log.range(of: "ClipboardSwitch off"))
        XCTAssertTrue(on.lowerBound < text.lowerBound && text.lowerBound < v.lowerBound && v.lowerBound < off.lowerBound, log)
        XCTAssertTrue(log.contains("Key usage=0xE3 down"), "Command for a Mac")
        XCTAssertFalse(log.contains("WARNING"))

        let got = expectation(description: "copied")
        c.link.copy { r in
            XCTAssertEqual(r.text, "from there")
            XCTAssertNil(r.png)
            XCTAssertFalse(r.isPrivate)
            got.fulfill()
        }
        wait(for: [got], timeout: 5)
    }

    func testTypesTheClipboard() throws {
        let (host, c) = try session()
        XCTAssertTrue(until(5) { c.state.typesClipboard }, "\(c.state)")
        c.link.type(try ClipboardTyping.Text("one ß\ntwo\n"))
        XCTAssertTrue(until(5) { host.log.contains("Text 'two'") }, host.log)
        XCTAssertTrue(host.log.contains("Text 'one ß'") && host.log.contains("Key usage=0x28 down"), host.log)
        XCTAssertFalse(host.log.contains("ClipboardSwitch") || host.log.contains(#"'one ß\ntwo"#), "nothing goes to the clipboard there")
        // A key stops it, and types nothing itself.
        c.link.type(try ClipboardTyping.Text(String(repeating: "x", count: 4000) + "END"))
        XCTAssertTrue(until(5) { host.log.contains("Text 'xxxx") }, host.log)
        for down in [true, false] { c.link.send(.key(0x05, down: down)) }
        c.link.send(.key(0x06, down: true))
        XCTAssertTrue(until(5) { host.log.contains("Key usage=0x06 down") }, host.log)
        let typed = host.log.components(separatedBy: "Text 'xxxx").count
        XCTAssertFalse(until(0.5) { host.log.components(separatedBy: "Text 'xxxx").count > typed })
        XCTAssertFalse(host.log.contains("Key usage=0x05 down") || host.log.contains("END"))
        XCTAssertTrue(host.log.components(separatedBy: "Text 'xxxx").last?.contains("ReleaseAll") == true, "the other computer stops, too")
    }

    func testCopyGivesUp() throws {
        let (host, c) = try session()
        let got = expectation(description: "gave up")
        c.link.copy { XCTAssertTrue($0.isEmpty); got.fulfill() }
        wait(for: [got], timeout: 5)
        // A disconnect would also give an empty result.
        XCTAssertTrue(until(5) { host.log.contains("ClipboardSwitch off") }, host.log)
        XCTAssertTrue(host.log.contains("Key usage=0x06 down"), host.log)
    }

    /// A decoder that starts slowly doesn't hold up the connection: keys go on, and it isn't given up.
    func testSlowDecoder() throws {
        let (host, c) = try session()
        defer { withExtendedLifetime(host) {} }
        let before = c.phases.count, frames = c.frames
        c.stall(7)
        XCTAssertTrue(until(2) { c.frames > frames })
        c.link.send(.key(0x04, down: true))
        XCTAssertTrue(until(1) { host.log.contains("Key usage=0x04 down") }, "a key arrives meanwhile")
        XCTAssertFalse(until(8) { c.state.phase != .streaming }, "\(c.state.overlay.card)")
        XCTAssertEqual(c.phases.count, before)
        let then = c.frames
        XCTAssertTrue(until(3) { c.frames > then + 5 }, "the picture goes on")
    }

    /// A Linux desktop that asks somebody there first. Several displays: the chosen one, as before §13.
    func testWaitsUntilSomebodyThereAllowsIt() throws {
        let (host, c) = try session(["--host-type", "linux", "--first-picture-after", "6"])
        defer { withExtendedLifetime(host) {} }
        XCTAssertTrue(until(5) { c.state.noPicture?.contains("allow this") == true }, "\(c.state)")
        XCTAssertEqual(c.state.phase, .streaming)
        XCTAssertEqual(c.frames, 0)
        XCTAssertTrue(until(6) { c.frames > 5 && c.state.noPicture == nil })
        XCTAssertFalse(c.phases.contains(.idle), "one connection all the time")
        XCTAssertFalse(host.log.contains("StreamOpen"), "one display, until somebody opens another")
    }

    /// The app itself stood still: the answers are there, only not read yet.
    func testAPauseHereIsNotSilenceThere() throws {
        let (host, c) = try session()
        defer { withExtendedLifetime(host) {} }
        let before = c.phases.count
        c.link.queue.async { Thread.sleep(forTimeInterval: 7) }
        XCTAssertFalse(until(9) { c.state.phase != .streaming }, "\(c.state.overlay.card)")
        XCTAssertEqual(c.phases.count, before)
        XCTAssertNil(c.state.silence)
    }

    func testReconnectsAfterTheHostWasGone() throws {
        let (host, c) = try session()
        host.stop()
        XCTAssertTrue(until(5) { if case .retrying = c.state.overlay.card { return true }; return false })
        XCTAssertTrue(c.state.overlay.dimsLastFrame)
        XCTAssertEqual(c.state.overlay.card.title, "Reconnecting to Desk")
        try host.run()
        let before = c.frames
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.frames > before }, host.log)
    }

    func testAHostThatStopsAnsweringWithoutClosing() throws {
        let (host, c) = try session(["--log-pings"])
        defer { host.freeze(false) }
        host.clearLog()
        XCTAssertTrue(until(3.5) { host.log.components(separatedBy: "ping queueing").count >= 6 }, host.log)
        host.freeze(true)
        XCTAssertTrue(until(5) { c.state.silence != nil })
        XCTAssertTrue(until(6) { c.state.phase == .idle && c.state.trouble == .silent }, "\(c.state)")
        let before = c.frames
        host.freeze(false)
        XCTAssertTrue(until(12) { c.state.phase == .streaming && c.frames > before }, host.log)
        XCTAssertNil(c.state.silence)
    }

    func testNetworkComesBack() throws {
        let (host, c) = try session()
        host.stop()
        XCTAssertTrue(until(20) { if case let .retrying(_, _, s) = c.state.overlay.card { return s >= 3 }; return false }, "waits longer and longer")
        c.link.networkChanged(online: false)
        XCTAssertTrue(until(2) { c.state.trouble == .offline })
        XCTAssertTrue(c.state.overlay.card.detail.contains("no connection"), c.state.overlay.card.detail)
        XCTAssertNil(c.state.overlay.card.countdownText)
        try host.run()
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(2) { c.state.phase == .streaming }, "at once, not after the countdown: \(host.log)")
    }

    func testLostInTheBackgroundNegotiatesInputAgain() throws {
        let (host, c) = try session()
        XCTAssertTrue(c.state.typesClipboard && c.state.clipboardImages)
        c.link.enterBackground()
        XCTAssertTrue(until(5) { host.log.contains("ReleaseAll") }, host.log)
        host.stop()
        guard until(5, { c.state.phase == .paused }) else { return XCTFail("\(c.state)") }
        XCTAssertTrue(c.state.caps.isEmpty)
        XCTAssertFalse(c.state.clipboard || c.state.clipboardImages)
        XCTAssertNil(c.state.displays)

        try host.run(["--no-text", "--clip-formats", "1"])
        c.link.networkChanged(online: true)
        c.link.send(.key(0x05, down: true))
        XCTAssertEqual(c.link.queue.sync { c.state.phase }, .paused, "only coming back to the app should reconnect")
        c.link.enterForeground()
        guard until(10, { c.state.phase == .streaming && c.state.caps.contains(.scroll) && c.state.clipboard }) else { return XCTFail(host.log) }
        XCTAssertEqual(c.phases.filter { $0 == .pairing }.count, 1)
        XCTAssertFalse(c.state.clipboardImages)
        XCTAssertFalse(c.state.typesClipboard)

        c.link.send(.text("unsupported"))
        let ui = SessionControls(mode: .direct)
        ui.takesText = c.state.caps.contains(.text)
        ui.send = { c.link.send($0) }
        XCTAssertEqual(ui.type("a字"), ["字"])
        XCTAssertTrue(until(5) { host.log.contains("Key usage=0x04 up") }, host.log)
        XCTAssertTrue(host.log.contains("Key usage=0x04 down"), host.log)
        XCTAssertFalse(host.log.contains("Key usage=0x05") || host.log.contains("Text '"), host.log)
    }

    func testWaitsForBothTheNetworkAndAWindow() throws {
        let (host, c) = try session()
        host.stop()
        XCTAssertTrue(until(5) { c.state.phase == .idle })
        c.link.enterBackground()
        XCTAssertTrue(until(2) { c.state.phase == .paused })
        try host.run()
        c.link.networkChanged(online: true)
        XCTAssertFalse(until(1.5) { c.state.phase != .paused }, "even after the old retry was due")
        c.link.networkChanged(online: false)
        c.link.enterForeground()
        XCTAssertTrue(until(2) { c.state.trouble == .offline })
        XCTAssertFalse(until(1.5) { c.state.phase != .idle })
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(5) { c.state.phase == .streaming }, host.log)
        XCTAssertEqual(c.phases.filter { $0 == .connecting }.count, 2)
    }

    func testTryNowCanStillReachALocalComputer() throws {
        let (host, c) = try session()
        c.link.networkChanged(online: false)
        host.stop()
        XCTAssertTrue(until(5) { c.state.trouble == .offline })
        try host.run()
        c.link.reconnect()
        XCTAssertTrue(until(5) { c.state.phase == .streaming && c.state.trouble == nil }, host.log)
    }

    func testNetworkChangeWhileWaitingForTheHandshake() throws {
        let (host, c) = try session()
        host.freeze(true)
        defer { host.freeze(false) }
        c.link.reconnect()
        XCTAssertTrue(until(2) { c.state.phase == .handshaking })
        for _ in 0..<3 { c.link.networkChanged(online: true) }
        XCTAssertTrue(until(3) { c.phases.filter { $0 == .handshaking }.count == 3 }, "\(c.phases)")
        host.freeze(false)
        XCTAssertTrue(until(5) { c.state.phase == .streaming }, host.log)
        XCTAssertEqual(c.phases.filter { $0 == .connecting }.count, 3)
    }

    func testChecksTheOldStreamAfterChangingNetworks() throws {
        let (host, c) = try session()
        let frames = c.frames
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(2) { c.frames > frames + 3 })
        XCTAssertFalse(until(2.5) { c.state.phase != .streaming }, "a working stream stays")
        host.freeze(true)
        defer { host.freeze(false) }
        // Let the last bytes that were already in flight arrive.
        Thread.sleep(forTimeInterval: 0.3)
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(4) { c.state.phase == .handshaking }, "before the usual silence timeout: \(c.phases)")
        host.freeze(false)
        XCTAssertTrue(until(5) { c.state.phase == .streaming }, host.log)
    }

    func testSleepOutlastsTheBackgroundTimer() throws {
        final class Clock: @unchecked Sendable {
            // Read and advanced only on the link's queue.
            var now = ContinuousClock.now
        }
        let clock = Clock(), host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host, continuousNow: { clock.now })
        XCTAssertTrue(c.pair(), host.log)
        c.link.enterBackground()
        c.link.queue.async { clock.now += .seconds(SessionLink.keptInBackground + 1) }
        c.link.enterForeground()
        c.link.enterForeground()
        XCTAssertTrue(until(5) { c.phases.filter { $0 == .streaming }.count == 2 }, host.log)
        XCTAssertEqual(c.phases.suffix(5), [.paused, .connecting, .handshaking, .authenticating, .streaming])
    }

    func testLockedComputer() throws {
        let (host, c) = try session(["--lock-on-key"])
        XCTAssertTrue(c.state.typesClipboard)
        XCTAssertFalse(c.state.unlocksHere || c.state.asksForPassword)
        c.link.send(.key(0x14, down: true)); c.link.send(.key(0x14, down: false))
        XCTAssertTrue(until(5) { c.state.unlocksHere }, host.log)
        XCTAssertTrue(c.state.screenWords?.contains("Unlock it here") == true, "\(c.state.screenWords ?? "")")
        XCTAssertTrue(c.state.asksForPassword)
        XCTAssertFalse(c.state.overlay.card.isVisible, "the picture stays usable")
        XCTAssertFalse(c.state.typesClipboard)
        c.link.type(try ClipboardTyping.Text("from the clipboard"))
        c.link.send(.key(0x28, down: true)); c.link.send(.key(0x28, down: false))
        XCTAssertTrue(until(5) { !c.state.unlocksHere && c.state.screenWords == nil })
        XCTAssertFalse(c.state.asksForPassword)
        XCTAssertTrue(c.state.typesClipboard)
        c.link.type(try ClipboardTyping.Text("back at the desktop"))
        XCTAssertTrue(until(5) { host.log.contains("Text 'back at the desktop'") }, host.log)
        XCTAssertFalse(host.log.contains("Text 'from the clipboard'"), host.log)
    }

    func testKeepsAPictureOnlyOfTheDesktop() throws {
        let (host, c) = try session(["--lock-on-key"])
        XCTAssertTrue(until(8) { c.pictures == [.take, .keep] }, "\(c.pictures) \(host.log)")
        XCTAssertEqual(c.pictureKeys, try c.store.load().pairedKeys)
        // The next one is taken, and then the computer says that it is locked.
        XCTAssertTrue(until(8) { c.pictures.count == 3 })
        c.link.send(.key(0x14, down: true)); c.link.send(.key(0x14, down: false))
        XCTAssertTrue(until(1.5) { c.pictures == [.take, .keep, .take, .drop] }, "\(c.pictures)")
        Thread.sleep(forTimeInterval: 6)
        XCTAssertEqual(c.pictures.count, 4, "nothing while it is locked")
    }

    func testKeepsNoPictureOfAComputerThatDoesNotSay() throws {
        let (host, c) = try session()
        // Discarding the host ends the stream, sometimes before the first frame.
        defer { withExtendedLifetime(host) {} }
        let before = c.frames
        Thread.sleep(forTimeInterval: 6)
        XCTAssertGreaterThan(c.frames, before, "\(c.state)\n\(c.log)\n\(host.log)")
        XCTAssertEqual(c.state.phase, .streaming, "\(c.phases)")
        XCTAssertEqual(c.pictures, [])
    }

    func testBackground() throws {
        let (host, c) = try session()
        c.link.enterBackground()
        XCTAssertTrue(until(5) { host.log.contains("ReleaseAll") })
        Thread.sleep(forTimeInterval: 0.1)
        let still = c.frames
        Thread.sleep(forTimeInterval: 0.4)
        XCTAssertEqual(c.frames, still, "nothing is decoded in the background")
        XCTAssertEqual(c.state.phase, .streaming, "but the connection stays for a while")
        c.link.enterForeground()
        XCTAssertTrue(until(5) { c.frames > still })
        XCTAssertTrue(host.log.contains("RequestKeyframe"))
        XCTAssertEqual(c.phases.filter { $0 == .streaming }.count, 1)

        c.link.enterBackground()
        let left = expectation(description: "left")
        c.link.leaveNow { left.fulfill() }
        wait(for: [left], timeout: 5)
        XCTAssertEqual(c.state.phase, .paused)
        XCTAssertTrue(until(5) { host.log.contains("session ended") })
        c.link.enterForeground()
        XCTAssertTrue(until(10) { c.state.phase == .streaming })
    }

    func testDisplays() throws {
        let (host, c) = try session(["--displays", "3"])
        let other = try XCTUnwrap(c.state.displays?.list.first { $0.id != c.state.displays?.streamed })
        c.link.selectDisplay(other.id)
        XCTAssertTrue(until(5) { c.state.displays?.streamed == other.id }, host.log)
        XCTAssertTrue(until(2) { !c.notices.isEmpty })
        // The next session goes back to it.
        c.link.reconnect()
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.state.displays?.streamed == other.id }, host.log)
    }

    func testAskForMorePixels() throws {
        let (host, c) = try session()
        c.link.setZoom(1.5)
        XCTAssertTrue(until(3) { host.log.contains("ViewSize 3024x1394") }, host.log)  // all that its display has
    }

    /// The device was turned, or a monitor connected, between ClientHello and the answer: nothing may be sent then.
    func testTheScreenChangesBeforeTheAnswer() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let monitor = (w: 1920, h: 1080), asked = PictureSize.start(monitor)
        let c = Client(host, onPhase: { link, phase in if phase == .authenticating { link.setScreen(CGSize(width: monitor.w, height: monitor.h)) } })
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(3) { host.log.contains("ViewSize \(asked.w)x\(asked.h)") }, host.log)
        XCTAssertTrue(host.log.contains("view=1704x786"), "ClientHello still had the old one")
    }
}

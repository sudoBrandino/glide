import GlideCore
import XCTest
@testable import GlideKit

/// Power commands and the privacy screen (PROTOCOL.md §12) against the mock host, which only plays them.
final class PowerTests: XCTestCase {
    /// As a Mac: everything, and it locks itself when somebody there takes the screen back.
    private static let all = ["--power", "31", "--privacy", "19", "--card", "127.0.0.2"]
    /// A host ends when nothing holds it any more.
    private var hosts: [MockHost] = []

    override func tearDown() { hosts = [] }

    private func session(_ options: [String] = all, restartLimit: TimeInterval = Wake.restartLimit) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"] + options)
        hosts.append(host)
        let c = Client(host, restartLimit: restartLimit)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.power != nil && c.state.host != .unknown && c.state.caps.contains(.scroll) }, "\(c.state)")
        return (host, c)
    }

    private func press(_ c: Client, _ usage: UInt16) { for down in [true, false] { c.link.send(.key(usage, down: down)) } }
    /// The mock host's privacy screen ends for that reason.
    private func ends(_ c: Client, _ reason: UInt8) { press(c, 0x1D + UInt16(reason)) }
    private func hears(_ c: Client, _ words: String) -> Bool { until(5) { c.notices.contains { $0.contains(words) } } }

    /// Chooses it and says yes to the question.
    private func agree(_ c: Client, _ a: PowerAction, file: StaticString = #filePath, line: UInt = #line) throws {
        c.link.choosePower(a)
        XCTAssertTrue(until(5) { c.state.asks != nil }, file: file, line: line)
        c.link.confirmPower(try XCTUnwrap(c.state.asks, file: file, line: line).chosen)
    }

    func testTheMenuHasWhatTheHostOffers() throws {
        let (_, c) = try session()
        // The card is in no network of this phone, and it couldn't wake it from there either.
        XCTAssertEqual(c.state.power, PowerMenu(actions: [(.lock, false), (.sleep, true), (.signOut, true), (.restart, true), (.shutDown, true)], hidden: false))
        XCTAssertFalse(c.state.asksToHide, "nothing can go wrong there")
        XCTAssertTrue(until(2) { (try? c.store.load().wakeCards(for: c.target).count) == 1 }, "the cards are kept as before")

        let (_, some) = try session(["--power", "9", "--power-flags", "0", "--privacy", "3"])
        XCTAssertEqual(some.state.power, PowerMenu(actions: [(.lock, true), (.restart, true)], hidden: false))
        XCTAssertTrue(some.state.asksToHide, "it can't lock itself")
    }

    func testNoMenuWithoutAnOffer() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--card", "127.0.0.2"])
        let c = Client(host)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { (try? c.store.load().wakeCards(for: c.target).count) == 1 })
        XCTAssertNil(c.state.power)
    }

    func testLocksWithoutAQuestion() throws {
        let (host, c) = try session()
        c.link.choosePower(.lock)
        XCTAssertTrue(until(5) { c.state.unlocksHere }, host.log)
        XCTAssertNil(c.state.asks)
        XCTAssertTrue(host.log.contains("PowerCommand 0"))
        XCTAssertEqual(c.seconds("Locking the Mac…"), 4)
        XCTAssertTrue(c.log.contains("power: action 0, status 0"))
        XCTAssertNotNil(c.state.power, "a locked computer can still be restarted")
    }

    func testANoSendsNothing() throws {
        let (host, c) = try session()
        c.link.choosePower(.sleep)
        XCTAssertTrue(until(5) { c.state.asks != nil })
        let asks = try XCTUnwrap(c.state.asks)
        XCTAssertEqual(asks.question.title, "Put “Test host” to sleep?")
        XCTAssertEqual(asks.question.text, "This iPhone can’t wake it. Somebody has to wake it there before you can use it again.")
        XCTAssertFalse(asks.byComputer)
        c.link.choosePower(.restart)
        c.link.declinePower(asks.chosen)
        XCTAssertTrue(until(5) { c.state.asks == nil })
        XCTAssertFalse(until(0.5) { host.log.contains("PowerCommand") || c.state.asks != nil }, "one question at a time")
        XCTAssertEqual(c.state.phase, .streaming)
    }

    func testRefusals() throws {
        let (_, c) = try session(Self.all + ["--power-answers", "1,2,3,4"])
        for (status, words) in ["“Restart” isn’t allowed on the Mac.", "“Restart” isn’t possible on the Mac.", "The Mac didn’t restart."].enumerated() {
            try agree(c, .restart)
            XCTAssertTrue(hears(c, words), "\(c.notices)")
            XCTAssertEqual(c.seconds(words), 8, "there is more to read")
            XCTAssertTrue(c.log.contains("power: action 3, status \(status + 1)"))
        }
        try agree(c, .restart)
        XCTAssertTrue(hears(c, "The Mac needs permission for this."))
        XCTAssertEqual(c.state.phase, .streaming)
    }

    /// The mock host is there again at once: a viewer that tried would get in.
    func testStaysAwayAfterItWasSentAway() throws {
        for (a, line) in [(PowerAction.sleep, "Test host is asleep."), (.signOut, "You signed out of Test host. Somebody has to sign in there first."), (.shutDown, "Test host is shut down.")] {
            let (host, c) = try session()
            try agree(c, a)
            XCTAssertTrue(until(5) { c.state.phase == .stopped }, host.log)
            XCTAssertTrue(host.log.contains("PowerCommand \(a.rawValue)"))
            XCTAssertEqual(DeviceWords(device: "iPhone").page(c.state), PageWords(title: "Disconnected from Test host", detail: line, action: .tryAgain))
            XCTAssertNil(c.state.power)
            XCTAssertFalse(until(2.5) { c.state.phase != .stopped }, "\(a)")
            c.link.reconnect()
            XCTAssertTrue(until(10) { c.state.phase == .streaming }, "when the person wants it: \(host.log)")
            XCTAssertNil(c.state.trouble)
        }
    }

    func testStaysAwayAlsoInTheBackground() throws {
        let (host, c) = try session()
        try agree(c, .sleep)
        c.link.enterBackground()
        XCTAssertTrue(until(5) { c.state.phase == .stopped }, "\(c.phases) \(c.log) \(host.log)")
        c.link.networkChanged(online: false)
        c.link.enterForeground()
        c.link.networkChanged(online: true)
        XCTAssertFalse(until(1) { c.state.phase != .stopped })
        XCTAssertEqual(c.state.trouble, .ended(.asleep))
    }

    #if os(Linux)
    func testSleepReplyAndCloseInOneReadNotification() throws {
        let (host, c) = try session()
        try agree(c, .sleep)
        c.link.enterBackground()
        // The Linux stand-in writes on a separate queue. Let the host finish
        // while the session queue is still busy, with the last bytes unread.
        c.link.queue.async { until(5) { host.log.contains("session ended") } }
        XCTAssertTrue(until(5) { c.state.phase == .stopped }, "\(c.phases) \(c.log) \(host.log)")
        XCTAssertEqual(c.state.trouble, .ended(.asleep))
    }
    #endif

    func testComesBackAfterARestart() throws {
        let (host, c) = try session()
        try agree(c, .restart)
        XCTAssertTrue(until(5) { host.log.contains("PowerCommand 3") && c.notices.contains("Restarting the Mac…") })
        host.stop()
        XCTAssertTrue(until(5) { c.state.trouble == .ended(.restarting) }, "\(c.state)")
        let page = PageWords(title: "Test host is restarting", detail: "Waiting for it to come back. This can take a few minutes.", action: .tryNow)
        XCTAssertFalse(until(3) { DeviceWords(device: "iPhone").page(c.state) != page }, "also while it tries: \(c.state)")
        c.link.reconnect()
        XCTAssertFalse(until(1) { DeviceWords(device: "iPhone").page(c.state) != page }, "“Try now” doesn't forget it")
        try host.run()
        XCTAssertTrue(until(10) { c.state.phase == .streaming }, host.log)
        XCTAssertNil(c.state.trouble)
        // The next loss has nothing to do with that.
        host.stop()
        XCTAssertTrue(until(5) { c.state.trouble != nil && c.state.trouble != .ended(.restarting) })
    }

    func testNetworkReturningAfterRestartDeadlineDoesNotRedial() throws {
        final class Clock: @unchecked Sendable {
            var now = ContinuousClock.now
        }
        let clock = Clock()
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"] + Self.all)
        let c = Client(host, restartLimit: 10, continuousNow: { clock.now })
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.power != nil })
        try agree(c, .restart)
        XCTAssertTrue(until(5) { c.notices.contains("Restarting the Mac…") })
        c.link.networkChanged(online: false)
        host.stop()
        guard until(5, { c.state.trouble == .offline }) else { return XCTFail("\(c.state)") }
        c.link.queue.async { clock.now += .seconds(11) }
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(2) { c.state.phase == .stopped })
        XCTAssertEqual(c.state.trouble, .ended(.restarting))
        XCTAssertEqual(c.phases.filter { $0 == .connecting }.count, 1)
    }

    func testARestartThatTakesTooLong() throws {
        let (host, c) = try session(restartLimit: 4)
        try agree(c, .restart)
        XCTAssertTrue(until(5) { c.notices.contains("Restarting the Mac…") })
        host.stop()
        XCTAssertTrue(until(10) { c.state.phase == .stopped }, "\(c.state)")
        XCTAssertEqual(DeviceWords(device: "iPhone").page(c.state)?.detail, "Test host hasn’t come back after the restart. Somebody may have to sign in there first.")
        try host.run()
        c.link.reconnect()
        XCTAssertTrue(until(10) { c.state.phase == .streaming }, host.log)
    }

    func testAnOldQuestionReachesNoNewConnection() throws {
        let (host, c) = try session()
        c.link.choosePower(.shutDown)
        XCTAssertTrue(until(5) { c.state.asks != nil })
        let old = try XCTUnwrap(c.state.asks)
        c.link.reconnect()
        XCTAssertTrue(until(5) { c.state.asks == nil }, "it goes with its connection")
        XCTAssertTrue(until(10) { c.phases.filter { $0 == .streaming }.count == 2 && c.state.power != nil }, host.log)
        c.link.confirmPower(old.chosen)
        XCTAssertFalse(until(0.7) { host.log.contains("PowerCommand") })
        XCTAssertEqual(c.state.phase, .streaming)
    }

    func testHidesAndShows() throws {
        let (host, c) = try session()
        c.link.chooseHiding()
        XCTAssertTrue(until(5) { c.state.power?.hidden == true }, host.log)
        XCTAssertEqual(c.seconds("The screens of the Mac are black now. Only you see the desktop."), 6)
        XCTAssertTrue(c.log.contains("privacy screen: on (reason 0)"))
        c.link.chooseHiding()
        XCTAssertTrue(until(5) { c.state.power?.hidden == false }, host.log)
        XCTAssertTrue(hears(c, "show the desktop again"))
        XCTAssertTrue(host.log.contains("PrivacySwitch 1") && host.log.contains("PrivacySwitch 0"))
    }

    func testSaysFirstWhatIsNotHidden() throws {
        let (host, c) = try session(["--privacy", "55", "--host-type", "windows"])  // parts show, and it can't tell about a password
        XCTAssertTrue(c.state.asksToHide)
        c.link.chooseHiding()
        XCTAssertTrue(until(5) { c.state.asks != nil })
        let asks = try XCTUnwrap(c.state.asks)
        XCTAssertEqual(asks.question.title, "Hide the screen of “Test host”?")
        XCTAssertFalse(host.log.contains("PrivacySwitch"))
        c.link.confirmPower(asks.chosen)
        XCTAssertTrue(until(5) { c.state.power?.hidden == true && c.state.asks == nil }, host.log)
        XCTAssertFalse(c.state.asksToHide, "showing it again needs no question")
    }

    func testWhyItIsNotHidden() throws {
        let (_, c) = try session()
        for (reason, words) in [(PrivacyReason.noGuard, "didn’t start there"), (PrivacyReason.noPassword, "not to ask for a password"), (PrivacyReason.takenBack, "10 minutes after that")] {
            ends(c, reason)
            XCTAssertTrue(hears(c, words), "\(c.notices)")
        }
        c.link.chooseHiding()
        XCTAssertTrue(until(5) { c.state.power?.hidden == true })
        ends(c, PrivacyReason.endedLocally)
        XCTAssertTrue(hears(c, "Somebody at the Mac took it back. It is locked now."))
        XCTAssertEqual(c.state.power?.hidden, false)
        XCTAssertNil(c.state.asks, "it is locked: nothing to ask")
    }

    func testOffersToLockAComputerThatIsOpen() throws {
        let (host, c) = try session()
        ends(c, PrivacyReason.notLocked)
        XCTAssertTrue(until(5) { c.state.asks != nil })
        let asks = try XCTUnwrap(c.state.asks)
        XCTAssertEqual(asks.question.title, "“Test host” is NOT locked")
        XCTAssertEqual(asks.question.yes, "Lock It Now")
        XCTAssertTrue(asks.byComputer)
        c.link.confirmPower(asks.chosen)
        XCTAssertTrue(until(5) { c.state.unlocksHere && c.state.asks == nil }, host.log)
        XCTAssertTrue(host.log.contains("PowerCommand 0"))
        XCTAssertFalse(until(0.5) { c.state.asks != nil })
    }

    func testALockScreenAnswersThat() throws {
        let (host, c) = try session(Self.all + ["--lock-on-key"])
        ends(c, PrivacyReason.notLocked)
        XCTAssertTrue(until(5) { c.state.asks?.byComputer == true })
        press(c, 0x14)
        XCTAssertTrue(until(5) { c.state.unlocksHere && c.state.asks == nil }, host.log)
        // Also while it waits behind another question.
        press(c, 0x28)
        c.link.choosePower(.restart)
        XCTAssertTrue(until(5) { c.state.asks != nil && !c.state.unlocksHere })
        ends(c, PrivacyReason.notLocked)
        XCTAssertTrue(until(5) { c.notices.filter { $0.contains("is NOT locked") }.count == 2 })
        press(c, 0x14)
        XCTAssertTrue(until(5) { c.state.unlocksHere })
        let asks = try XCTUnwrap(c.state.asks)
        XCTAssertFalse(asks.byComputer, "the person's own question stays")
        c.link.declinePower(asks.chosen)
        XCTAssertTrue(until(5) { c.state.asks == nil })
        XCTAssertFalse(until(0.5) { c.state.asks != nil })
    }

    func testOneQuestionAfterTheOther() throws {
        let (host, c) = try session()
        c.link.choosePower(.restart)
        XCTAssertTrue(until(5) { c.state.asks != nil })
        let mine = try XCTUnwrap(c.state.asks)
        ends(c, PrivacyReason.notLocked)
        XCTAssertTrue(hears(c, "The Mac is NOT locked"), "said at once")
        XCTAssertEqual(c.state.asks, mine, "asked when the other one is answered")
        c.link.declinePower(mine.chosen)
        XCTAssertTrue(until(5) { c.state.asks?.byComputer == true })
        // Something chosen before it could be seen goes first, and it comes again.
        c.link.choosePower(.shutDown)
        XCTAssertTrue(until(5) { c.state.asks?.byComputer == false })
        c.link.declinePower(try XCTUnwrap(c.state.asks).chosen)
        XCTAssertTrue(until(5) { c.state.asks?.byComputer == true })
        c.link.declinePower(try XCTUnwrap(c.state.asks).chosen)
        XCTAssertTrue(until(5) { c.state.asks == nil })
        XCTAssertFalse(until(0.5) { c.state.asks != nil || host.log.contains("PowerCommand") }, "a no is an answer")
    }

    // MARK: Words

    func testSaysWhichDeviceCannotWakeIt() {
        let caps = PowerCaps(actions: PowerAction.sleep.bit)
        for device in ["iPhone", "iPad"] {
            var p = HostPower(device: device, canWake: false)
            for _ in 0..<2 {
                p.connected()
                p.offered(caps, near: false)
                XCTAssertEqual(p.chosen(.sleep, on: "Studio", .mac).question?.text,
                               "This \(device) can’t wake it. Somebody has to wake it there before you can use it again.", "also in the next connection")
            }
        }
        var mac = HostPower()
        mac.connected()
        mac.offered(caps, near: false)
        XCTAssertEqual(mac.chosen(.sleep, on: "Studio", .mac).question?.text,
                       "This Mac can’t wake it: that works only from the same network. Somebody has to wake it there before you can use it again.")
    }

    func testThePageAfterACommand() {
        let w = DeviceWords(device: "iPad")
        var s = LinkState()
        (s.label, s.hostName, s.hasStreamed) = ("Desk", "Studio", true)
        for (e, line) in [(HostPower.Ended.asleep, "Studio is asleep."), (.signedOut, "You signed out of Studio. Somebody has to sign in there first."),
                          (.off, "Studio is shut down."), (.restarting, "Studio hasn’t come back after the restart. Somebody may have to sign in there first.")] {
            s.phase = .stopped
            s.trouble = .ended(e)
            s.overlay.stopped(title: "", detail: "")
            XCTAssertEqual(w.page(s), PageWords(title: "Disconnected from Studio", detail: line, action: .tryAgain))
        }
        s.phase = .idle
        s.overlay.retrying(title: "", detail: "", until: 2, now: 0)
        XCTAssertEqual(w.page(s)?.title, "Studio is restarting")
        XCTAssertEqual(w.page(s)?.action, .tryNow)
    }
}

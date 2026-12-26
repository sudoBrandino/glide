import Foundation
import GlideCore
import Testing
@testable import glide_host

// MARK: Power commands and the privacy screen of a session (PROTOCOL.md §12). Nothing here reaches the system.

private final class FakeDesk: PowerDesk {
    private let lock = NSLock()
    private var stored: [PowerAction] = []
    var done: [PowerAction] { lock.withLock { stored } }
    var actions: UInt8 { PowerAction.lock.bit | PowerAction.sleep.bit | PowerAction.restart.bit }
    /// Called before each one.
    var before: () -> Void = {}
    func act(_ a: PowerAction) -> UInt8? {
        before()
        lock.withLock { stored.append(a) }
        return a == .restart ? PowerStatus.needsPermission : nil
    }
    var privacy: PrivacyFeatures { [.available, .locks] }
    var cards: [PowerCard] { [PowerCard(mac: [2, 0, 0, 0, 0, 1], kind: PowerCard.wired, ip: IPv4("192.168.1.50")!)] }
}

private final class FakeCurtain: PrivacyCurtain {
    private let mutex = NSLock()
    private var black = false, locked = false, taken = false
    /// Its windows close on the main thread, as the real ones do. Whether it was locked by then.
    var onMain = false
    private(set) var lockedFirst = false
    var isBlack: Bool { mutex.withLock { black } }
    func takeBack() { mutex.withLock { taken = true } }
    func cover() -> String? { mutex.withLock { black = true }; return nil }
    func uncover() {
        let close = { [self] in mutex.withLock { lockedFirst = locked; black = false } }
        if onMain { MainWork.shared.add(close) } else { close() }
    }
    var isGone: Bool { !isBlack }
    var refusal: UInt8? { nil }
    func event() -> PrivacyEvent? { mutex.withLock { taken ? .takenBack : nil } }
    func lock(again: Int) { mutex.withLock { locked = true } }
    var isLocked: Bool { mutex.withLock { locked } }
}

private final class FakeWatcher: PrivacyWatcher {
    private let lock = NSLock()
    private var heard = ""
    var said: String { lock.withLock { heard } }
    var isAlive: Bool { true }
    func beat() {}
    func going() { lock.withLock { heard += "g" } }
    func over() { lock.withLock { heard += "." } }
}

private final class Sent {
    private let lock = NSLock()
    private var stored: [Data] = []
    var all: [Data] { lock.withLock { stored } }
    func add(_ m: HostMessage) { lock.withLock { stored.append(m.encoded) } }

    func has(_ m: HostMessage) async -> Bool {
        for _ in 0..<500 {
            if all.contains(m.encoded) { return true }
            try? await Task.sleep(nanoseconds: 10_000_000)
        }
        return false
    }
}

/// Until it is so, up to a minute: a busy Mac takes that long. Then a moment more, in which nothing further may come.
private func settled(_ isSo: () -> Bool) async {
    let end = ContinuousClock.now + .seconds(60)
    while !isSo(), ContinuousClock.now < end { try? await Task.sleep(nanoseconds: 10_000_000) }
    try? await Task.sleep(nanoseconds: 800_000_000)
}

@Suite struct HostPowerTests {
    private let desk = FakeDesk(), curtain = FakeCurtain(), sent = Sent()

    private func session(_ host: PrivacyHost, relayed: Bool = false, commands: Bool = true, hiding: Bool = true, audit: @escaping (SessionPower.Note) -> Void = { _ in },
                         end: @escaping () -> Void = {}) -> SessionPower {
        let s = SessionPower(id: 1, viewer: Data([1]), desk: desk, hider: host, relayed: relayed, commands: commands, hiding: hiding, audit: audit, send: sent.add, endSession: end)
        s.start()
        return s
    }

    private func privacyHost() -> PrivacyHost { PrivacyHost(curtain: curtain, startGuard: { FakeWatcher() }) }

    @Test func offersWhatIsAllowed() async {
        _ = session(privacyHost())
        #expect(await sent.has(.powerCaps(PowerCaps(actions: desk.actions, flags: PowerCaps.unlocks, privacy: desk.privacy, cards: desk.cards))))
        _ = session(privacyHost(), relayed: true, hiding: false)
        #expect(await sent.has(.powerCaps(PowerCaps(actions: desk.actions, flags: PowerCaps.unlocks))))
    }

    @Test func answersCommands() async {
        let ended = Sent()
        let s = session(privacyHost(), end: { ended.add(.powerResult(action: 9, status: 9)) })
        s.command(PowerAction.shutDown.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.shutDown.rawValue, status: PowerStatus.notPossible)))
        s.command(PowerAction.restart.rawValue)
        s.command(PowerAction.lock.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.restart.rawValue, status: PowerStatus.needsPermission)))
        #expect(await sent.has(.powerResult(action: PowerAction.lock.rawValue, status: PowerStatus.failed)))  // too soon
        #expect(desk.done == [.restart])
        #expect(ended.all.isEmpty)
        s.allow(commands: false, hiding: true)
        s.command(PowerAction.lock.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.lock.rawValue, status: PowerStatus.notAllowed)))
    }

    @Test func nothingWaitsLongerThanItsSession() async {
        let runs = DispatchSemaphore(value: 0), goOn = DispatchSemaphore(value: 0)
        desk.before = { runs.signal(); goOn.wait() }
        let s = session(privacyHost())
        s.command(PowerAction.lock.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.lock.rawValue, status: PowerStatus.ok)))
        for _ in 0..<100 { s.command(9) }
        s.hide(true)
        s.stop()
        goOn.signal()
        await settled { !desk.done.isEmpty }
        #expect(desk.done == [.lock] && !curtain.isBlack)
        #expect(sent.all.count == 2)  // PowerCaps, and the first command's answer
    }

    @Test func onlySoManyWait() async {
        let goOn = DispatchSemaphore(value: 0)
        desk.before = { goOn.wait() }
        let s = session(privacyHost())
        s.command(PowerAction.lock.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.lock.rawValue, status: PowerStatus.ok)))
        for _ in 0..<100 { s.command(9) }
        goOn.signal()
        await settled { sent.all.count >= 2 + SessionPower.most }
        #expect(sent.all.count == 2 + SessionPower.most)
    }

    @Test func locksBeforeARestart() async {
        var black: [Bool] = []
        desk.before = { [curtain] in black.append(curtain.isBlack || !curtain.isLocked) }
        let s = session(privacyHost())
        s.hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        s.command(PowerAction.restart.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.restart.rawValue, status: PowerStatus.needsPermission)))
        #expect(black == [false])
    }

    @Test func anOrganizationSeesWhatWasDone() async {
        let lock = NSLock()
        var notes: [SessionPower.Note] = []
        let s = session(privacyHost(), audit: { n in lock.withLock { notes.append(n) } })
        s.command(PowerAction.shutDown.rawValue)  // not possible: nothing was done
        s.hide(false)
        s.hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        s.command(PowerAction.lock.rawValue)
        #expect(await sent.has(.powerResult(action: PowerAction.lock.rawValue, status: PowerStatus.ok)))
        curtain.takeBack()
        #expect(await sent.has(.privacyState(on: false, reason: PrivacyReason.endedLocally)))
        #expect(lock.withLock { notes } == [.hidden, .command(.lock), .shown(reason: PrivacyReason.endedLocally)])
    }

    @Test func asksOnlyOneQuestionAtATime() async {
        let q = OneAtATime(), answer = DispatchSemaphore(value: 0)
        #expect(q.start { answer.wait() })
        #expect(!q.start {})
        answer.signal()
        var again = false
        for _ in 0..<200 where !again {
            again = q.start {}
            if !again { try? await Task.sleep(nanoseconds: 10_000_000) }
        }
        #expect(again)
    }

    @Test func takingItBackLocksFirst() async {
        let s = session(privacyHost())
        s.hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        #expect(curtain.isBlack)
        curtain.takeBack()
        #expect(await sent.has(.privacyState(on: false, reason: PrivacyReason.endedLocally)))
        #expect(curtain.isLocked && !curtain.isBlack)
    }

    @Test func hidesNothingWithoutTheSecondProcess() async {
        session(PrivacyHost(curtain: curtain, startGuard: { nil })).hide(true)
        #expect(await sent.has(.privacyState(on: false, reason: PrivacyReason.noGuard)))
        #expect(!curtain.isBlack && !curtain.isLocked)
    }

    @Test func anotherViewerFindsALockedMac() async {
        let host = privacyHost()
        host.claim(viewer: Data([2]), able: true)
        #expect(!curtain.isLocked)
        session(host).hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        host.claim(viewer: Data([1]), able: true)
        #expect(!curtain.isLocked && curtain.isBlack)
        host.claim(viewer: Data([2]), able: true)
        #expect(curtain.isLocked && !curtain.isBlack)
    }

    /// Quitting, and the Mac going to sleep, wait on the main thread.
    @Test @MainActor func endsBeforeTheMainThreadGoesOn() async {
        let watcher = FakeWatcher(), lock = NSLock()
        var notes: [SessionPower.Note] = []
        curtain.onMain = true
        let host = PrivacyHost(curtain: curtain, startGuard: { watcher })
        host.finish()
        #expect(!curtain.isLocked, "nothing was hidden")
        let s = session(host, audit: { n in lock.withLock { notes.append(n) } })
        s.hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        host.finish()
        #expect(curtain.isLocked && curtain.lockedFirst && !curtain.isBlack)
        #expect(watcher.said == "g.")
        #expect(lock.withLock { notes } == [.hidden, .shown(reason: PrivacyReason.locked)])
    }

    @Test func turnedOffInTheSettings() async {
        let s = session(privacyHost())
        s.hide(true)
        #expect(await sent.has(.privacyState(on: true, reason: PrivacyReason.asked)))
        s.allow(commands: true, hiding: false)
        #expect(await sent.has(.privacyState(on: false, reason: PrivacyReason.notAllowed)))
        #expect(curtain.isLocked && !curtain.isBlack)
    }
}

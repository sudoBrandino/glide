import Foundation
@testable import GlideKit
import XCTest

final class SharedAudioTests: XCTestCase {
    private let a = UUID(), b = UUID()
    private var said: [String] = [], works = true
    private var commands: [UUID: [SharedAudio.Output]] = [:]

    private func audio() -> SharedAudio {
        SharedAudio(activate: { on, done in self.said.append(on ? "on" : "off"); done(self.works || !on) },
                    output: { id, action in self.commands[id, default: []].append(action) },
                    retry: { self.said.append("retry") })
    }
    private func seen() -> [String] { defer { said = [] }; return said }

    private var starts: [(Bool) -> Void] = []

    private func delayedAudio() -> SharedAudio {
        SharedAudio(activate: { on, done in
            self.said.append(on ? "on" : "off")
            if on { self.starts.append(done) } else { done(true) }
        }, output: { id, action in self.commands[id, default: []].append(action) },
        retry: { self.said.append("retry") })
    }

    func testSlowStartOnlyPlaysForRemainingWindows() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.use(b, true)
        s.suspend(a)
        s.again()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertTrue(commands.isEmpty)
        try XCTUnwrap(starts.first)(true)
        XCTAssertNil(commands[a])
        XCTAssertEqual(commands[b], [.play])
    }

    func testDisconnectThenReconnectDuringStart() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.use(a, false)
        s.use(a, true)
        XCTAssertEqual(seen(), ["on", "off", "on"])
        try XCTUnwrap(starts.first)(true)
        XCTAssertTrue(commands.isEmpty)
        try XCTUnwrap(starts.last)(true)
        XCTAssertEqual(commands[a], [.play])
    }

    func testHeadphoneRemovalDuringStartCannotResume() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.mute()
        try XCTUnwrap(starts.first)(true)
        s.routeChanged()
        XCTAssertEqual(seen(), ["on", "off"])
        XCTAssertEqual(commands[a], [.mute])
    }

    func testInterruptionAndResetInvalidatePendingStarts() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.taken()
        try XCTUnwrap(starts.first)(true)
        XCTAssertTrue(commands.isEmpty)
        s.over(resume: true)
        let stale = try XCTUnwrap(starts.last)
        s.reset()
        stale(false)
        XCTAssertEqual(seen(), ["on", "off", "on", "off", "on"])
        XCTAssertTrue(commands.isEmpty)
        try XCTUnwrap(starts.last)(true)
        XCTAssertEqual(commands[a], [.play])
    }

    func testRouteAndActivationCanReturnInEitherOrder() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.routeUnavailable()
        try XCTUnwrap(starts.first)(true)
        XCTAssertTrue(commands.isEmpty)
        s.routeChanged()
        XCTAssertEqual(commands[a], [.play])
        s.use(a, false)
        s.use(b, true)
        s.routeUnavailable()
        s.routeChanged()
        XCTAssertNil(commands[b])
        try XCTUnwrap(starts.last)(true)
        XCTAssertEqual(commands[b], [.play])
        XCTAssertEqual(seen(), ["on", "off", "on"])
    }

    func testFailedStartWithoutRouteWaitsForRouteThenActivatesAgain() throws {
        let s = delayedAudio()
        s.use(a, true)
        s.routeUnavailable()
        try XCTUnwrap(starts.first)(false)
        s.again()
        XCTAssertEqual(seen(), ["on"])
        s.routeChanged()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertTrue(commands.isEmpty)
        try XCTUnwrap(starts.last)(true)
        XCTAssertEqual(commands[a], [.play])
    }

    func testOneOfTwoWindowsCloses() {
        let s = audio()
        s.use(a, true)
        s.use(a, true)
        s.use(b, true)
        XCTAssertEqual(seen(), ["on"])
        s.use(a, false)
        XCTAssertEqual(seen(), [], "the other one still plays")
        s.routeChanged()
        XCTAssertEqual(commands[a], [.play, .pause])
        XCTAssertEqual(commands[b], [.play, .play])
        s.use(b, false)
        s.routeChanged()
        s.again()
        XCTAssertEqual(seen(), ["off"])
        XCTAssertEqual(commands[b], [.play, .play, .pause])
    }

    func testComesBackAfterACall() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.taken()
        s.use(b, true)
        s.routeChanged()
        s.again()
        XCTAssertEqual(seen(), ["on"], "not while the call goes on")
        XCTAssertEqual(commands[a], [.play, .pause])
        XCTAssertNil(commands[b])
        s.over(resume: true)
        s.over(resume: true)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .play])
        XCTAssertEqual(commands[b], [.play])
    }

    func testAMissingEndDoesNotKeepLaterSessionsSilent() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.use(a, false)
        XCTAssertEqual(seen(), ["on"], "iOS has switched it off already")
        s.use(b, true)
        s.over(resume: false)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[b], [.play], "a late end belongs to the old session")
    }

    func testDelayedDenialAfterRouteRecoveryStaysSilentInBothWindows() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.use(b, true)
        s.routeChanged()
        s.reset()
        s.again()
        s.over(resume: false)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .mute])
        XCTAssertEqual(commands[b], [.mute])
    }

    func testReconnectCannotBypassAnInterruption() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.suspend(a)
        s.use(a, true)
        s.routeChanged()
        XCTAssertEqual(commands[a], [.play, .pause])
        s.suspend(a)
        s.over(resume: false)
        s.use(a, true)
        XCTAssertEqual(commands[a], [.play, .pause, .mute])
        XCTAssertEqual(seen(), ["on"])
    }

    func testHiddenWindowsOnlyResumeOnAnAllowedRoute() {
        let s = audio()
        s.use(a, true)
        s.use(b, true)
        s.suspend(a)
        s.suspend(a)
        XCTAssertEqual(seen(), ["on"])
        s.suspend(b)
        s.routeChanged()
        XCTAssertEqual(seen(), ["off"])
        s.use(b, true)
        XCTAssertEqual(seen(), ["on"])
        s.mute()
        s.use(a, true)
        XCTAssertEqual(commands[a], [.play, .pause, .mute])
        XCTAssertEqual(commands[b], [.play, .pause, .play, .mute])
        XCTAssertEqual(seen(), ["off"])
    }

    func testNoResumeWaitsForUnmuteEvenAfterForegroundAndRetry() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.over(resume: false)
        s.over(resume: true)
        s.again()
        s.reset()
        s.use(a, true) // A state update already on its way when the mute was requested.
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .mute])
        s.use(a, false)
        s.use(a, true)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a]?.last, .play)
    }

    func testNoOutputUntilARouteIsAvailable() {
        let s = audio()
        s.use(a, true)
        s.routeUnavailable()
        s.routeUnavailable()
        s.use(b, true)
        s.again()
        XCTAssertEqual(commands[a], [.play, .pause])
        XCTAssertNil(commands[b])
        s.routeChanged()
        XCTAssertEqual(commands[a], [.play, .pause, .play])
        XCTAssertEqual(commands[b], [.play])
        s.routeUnavailable()
        s.use(a, false)
        s.use(b, false)
        s.routeChanged()
        XCTAssertEqual(seen(), ["on", "off"])
    }

    func testHeadphonesRemoved() {
        let s = audio()
        s.use(a, true)
        s.use(b, true)
        s.mute()
        s.routeChanged()
        s.mute()
        XCTAssertEqual(commands[a], [.play, .mute])
        XCTAssertEqual(commands[b], [.play, .mute])
        XCTAssertEqual(seen(), ["on", "off"])
    }

    func testConnectsDuringACall() {
        let s = audio()
        works = false
        s.use(a, true)
        s.again()
        XCTAssertEqual(seen(), ["on", "retry", "on", "retry"])
        s.taken()
        works = true
        s.again()
        XCTAssertNil(commands[a])
        XCTAssertEqual(seen(), [])
        s.over(resume: true)
        s.again()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play])
    }

    func testActivationRetryAfterInterruptionOnlyStartsRemainingWindows() {
        let s = audio()
        s.use(a, true)
        s.use(b, true)
        s.taken()
        works = false
        s.over(resume: true)
        s.use(b, false)
        XCTAssertEqual(seen(), ["on", "on", "retry"])
        works = true
        s.again()
        s.again()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .play])
        XCTAssertEqual(commands[b], [.play, .pause])
    }

    func testMediaServicesLossAndReset() {
        let s = audio()
        s.reset()
        XCTAssertEqual(seen(), [], "nobody plays")
        s.use(a, true)
        s.lost()
        s.use(b, true)
        s.again()
        s.routeChanged()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause])
        XCTAssertNil(commands[b])
        s.reset()
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .play])
        XCTAssertEqual(commands[b], [.play])
        s.reset()
        XCTAssertEqual(commands[b], [.play, .pause, .play], "a reset can come by itself")
    }

    func testResetDoesNotEndACall() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.reset()
        XCTAssertEqual(seen(), ["on"])
        s.over(resume: true)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .play])
    }

    func testAfterAReset() {
        let s = audio()
        s.reset()
        XCTAssertEqual(seen(), [])
        s.use(a, true)
        s.taken()
        s.suspend(a)
        s.reset()
        s.over(resume: true)
        XCTAssertEqual(seen(), ["on"], "the session is still hidden")
        s.use(a, true)
        XCTAssertEqual(seen(), ["on"])
        XCTAssertEqual(commands[a], [.play, .pause, .play])
    }
}

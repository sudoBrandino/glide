import Foundation
import GlideCore
import Testing

// MARK: The session window's status card, kept frame and keyboard pill (ViewerSessionOverlay)

@Suite struct ViewerSessionOverlayTests {
    // MARK: Card

    @Test func startsHiddenWithNothingKept() {
        let o = ViewerSessionOverlay()
        #expect(o.card == .hidden)
        #expect(!o.card.isVisible)
        #expect(o.card.actions.isEmpty)
        #expect(!o.streaming)
        #expect(!o.lastFrameKept)
        #expect(!o.dimsLastFrame)
        #expect(!o.showsKeyboardPill)
    }

    @Test func busyShowsSpinnerAndCancel() {
        var o = ViewerSessionOverlay()
        o.busy(title: SessionCardText.connecting("Gaming PC"), detail: "via Tailscale (100.64.0.7)")
        #expect(o.card == .busy(title: "Connecting to Gaming PC…", detail: "via Tailscale (100.64.0.7)", showCancel: true))
        #expect(o.card.isVisible)
        #expect(o.card.showsSpinner)
        #expect(o.card.title == "Connecting to Gaming PC…")
        #expect(o.card.detail == "via Tailscale (100.64.0.7)")
        #expect(o.card.countdownText == nil)
        #expect(o.card.actions == [.cancel])
    }

    @Test func busyWithoutCancel() {
        var o = ViewerSessionOverlay()
        o.busy(title: "Waiting for Studio to approve…", showCancel: false)
        #expect(o.card.detail.isEmpty)
        #expect(o.card.actions.isEmpty)
        #expect(o.card.showsSpinner)
    }

    @Test func retryingCountsDownWithActions() {
        var o = ViewerSessionOverlay()
        o.retrying(title: "Reconnecting to Gaming PC", detail: "Connection to Gaming PC lost (closed)", until: 104, now: 100)
        #expect(o.card == .retrying(title: "Reconnecting to Gaming PC", detail: "Connection to Gaming PC lost (closed)", secondsRemaining: 4))
        #expect(!o.card.showsSpinner)
        #expect(o.card.countdownText == "Retrying in 4 seconds…")
        #expect(o.card.actions == [.reconnectNow, .backToComputers])
        #expect(o.retryDeadline == 104)

        var changed = o.tick(now: 100.5)
        #expect(!changed)  // still rounds up to 4
        changed = o.tick(now: 101.2)
        #expect(changed)
        #expect(o.card.countdownText == "Retrying in 3 seconds…")
        changed = o.tick(now: 103.5)
        #expect(changed)
        #expect(o.card.countdownText == "Retrying in 1 second…")
        changed = o.tick(now: 104)
        #expect(changed)
        #expect(o.card.countdownText == "Retrying now…")
        changed = o.tick(now: 200)
        #expect(!changed)  // late ticks clamp at 0 and change nothing
        #expect(o.card.countdownText == "Retrying now…")
    }

    @Test func tickOutsideRetryingDoesNothing() {
        var o = ViewerSessionOverlay()
        o.busy(title: "Connecting to X…")
        let before = o
        var changed = o.tick(now: 1_000)
        #expect(!changed)
        #expect(o == before)
        o.stopped(title: "Couldn't connect to X", detail: "Refused")
        changed = o.tick(now: 1_000)
        #expect(!changed)
        #expect(o.card == .stopped(title: "Couldn't connect to X", detail: "Refused"))
    }

    @Test func stoppedOffersReconnectAndBack() {
        var o = ViewerSessionOverlay()
        o.stopped(title: SessionCardText.stopped("Studio", wasStreaming: false), detail: "Pairing cancelled on this Mac.")
        #expect(o.card.title == "Couldn't connect to Studio")
        #expect(o.card.actions == [.reconnect, .backToComputers])
        #expect(!o.card.showsSpinner)
        #expect(o.card.countdownText == nil)
        #expect(o.retryDeadline == 0)
    }

    @Test func streamStartHidesAnyCard() {
        var o = ViewerSessionOverlay()
        o.retrying(title: "t", detail: "d", until: 10, now: 0)
        o.streamStarted()
        #expect(o.card == .hidden)
        #expect(o.streaming)
        #expect(o.retryDeadline == 0)
        let changed = o.tick(now: 5)
        #expect(!changed)
    }

    @Test func leavingStreamingForAnyCardClearsStreaming() {
        let leaves: [(inout ViewerSessionOverlay) -> Void] = [
            { $0.busy(title: "b") },
            { $0.retrying(title: "r", detail: "", until: 3, now: 0) },
            { $0.stopped(title: "s", detail: "") },
        ]
        for leave in leaves {
            var o = ViewerSessionOverlay()
            o.streamStarted()
            leave(&o)
            #expect(!o.streaming)
            #expect(o.card.isVisible)
        }
    }

    // MARK: Countdown clamping

    /// Seconds from now to the deadline -> whole seconds shown (rounded up, clamped).
    @Test(arguments: [(5.0, 5), (0.1, 1), (0.0, 0), (-1.0, 0), (30.0, 30), (1e12, 86_400)])
    func secondsRemaining(_ ahead: Double, _ expected: Int) {
        #expect(SessionCard.secondsRemaining(until: 100 + ahead, now: 100) == expected)
    }

    @Test func secondsRemainingNonFinite() {
        #expect(SessionCard.secondsRemaining(until: .infinity, now: 0) == 0)
        #expect(SessionCard.secondsRemaining(until: .nan, now: 0) == 0)
        #expect(SessionCard.secondsRemaining(until: 5, now: -.infinity) == 0)
    }

    @Test func retryingWithPastDeadlineStartsAtZero() {
        var o = ViewerSessionOverlay()
        o.retrying(title: "t", detail: "d", until: 50, now: 60)
        #expect(o.card == .retrying(title: "t", detail: "d", secondsRemaining: 0))
        #expect(o.card.countdownText == "Retrying now…")
    }

    @Test(arguments: [(-3, "Retrying now…"), (0, "Retrying now…"), (1, "Retrying in 1 second…"), (2, "Retrying in 2 seconds…"),
                      (30, "Retrying in 30 seconds…")])
    func countdownText(_ seconds: Int, _ expected: String) {
        #expect(SessionCard.countdownText(seconds: seconds) == expected)
    }

    // MARK: Actions

    @Test func actionTitlesAndKeys() {
        #expect(SessionCardAction.cancel.title == "Cancel")
        #expect(SessionCardAction.reconnectNow.title == "Reconnect Now")
        #expect(SessionCardAction.reconnect.title == "Reconnect")
        #expect(SessionCardAction.backToComputers.title == "Back to Computers")
        #expect(SessionCardAction.allCases.filter(\.isPrimary) == [.reconnectNow, .reconnect])
        for a in SessionCardAction.allCases {
            // Nobody goes on without the protected connection by accident.
            #expect(a.keyEquivalent == (a.isPrimary ? "\r" : a == .continueWithout ? "" : "\u{1b}"))
        }
    }

    @Test func everyCardWithButtonsHasAWayOut() {
        let cards: [SessionCard] = [.busy(title: "b", detail: "", showCancel: true),
                                    .retrying(title: "r", detail: "", secondsRemaining: 2),
                                    .stopped(title: "s", detail: "")]
        for c in cards {
            let wayOut = c.actions.contains { $0 == .cancel || $0 == .backToComputers }
            #expect(wayOut)
            // At most one button answers Return, exactly one answers Escape.
            let returns = c.actions.filter { $0.keyEquivalent == "\r" }.count
            let escapes = c.actions.filter { $0.keyEquivalent == "\u{1b}" }.count
            #expect(returns <= 1)
            #expect(escapes == 1)
        }
    }

    // MARK: Kept (dimmed) last frame

    @Test func reconnectAfterAFrameKeepsItDimmed() {
        var o = ViewerSessionOverlay()
        o.freshStart()
        o.busy(title: "Connecting to X…")
        #expect(!o.dimsLastFrame)  // nothing shown yet: plain black
        o.streamStarted()
        #expect(!o.dimsLastFrame)
        o.streamEnded(frameOnScreen: true)
        o.retrying(title: SessionCardText.retrying("X", wasStreaming: true), detail: "lost", until: 2, now: 0)
        #expect(o.lastFrameKept)
        #expect(o.dimsLastFrame)
        // The retry fires: connecting again, still dimmed behind the busy card.
        o.streamEnded(frameOnScreen: true)
        o.busy(title: "Connecting to X…")
        #expect(o.dimsLastFrame)
        // The stream is back: the card goes, new frames replace the kept one.
        o.streamStarted()
        #expect(!o.lastFrameKept)
        #expect(!o.dimsLastFrame)
    }

    @Test func stoppedWithoutAFrameIsClear() {
        var o = ViewerSessionOverlay()
        o.busy(title: "Connecting to X…")
        o.streamEnded(frameOnScreen: false)
        o.stopped(title: "Couldn't connect to X", detail: "Refused")
        #expect(!o.lastFrameKept)
        #expect(!o.dimsLastFrame)
    }

    @Test func stoppedAfterAFrameStaysDimmed() {
        var o = ViewerSessionOverlay()
        o.streamStarted()
        o.streamEnded(frameOnScreen: true)
        o.stopped(title: SessionCardText.stopped("X", wasStreaming: true), detail: "The session with X ended.")
        #expect(o.card.title == "Disconnected from X")
        #expect(o.dimsLastFrame)
    }

    @Test func freshStartClearsTheKeptFrame() {
        var o = ViewerSessionOverlay()
        o.streamStarted()
        o.streamEnded(frameOnScreen: true)
        o.retrying(title: "r", detail: "", until: 5, now: 0)
        #expect(o.dimsLastFrame)
        o.freshStart()
        #expect(o.card == .hidden)
        #expect(!o.lastFrameKept)
        #expect(!o.dimsLastFrame)
        #expect(o.retryDeadline == 0)
    }

    @Test func keptFrameIsNotDimmedWithoutACard() {
        var o = ViewerSessionOverlay()
        o.streamEnded(frameOnScreen: true)
        #expect(o.lastFrameKept)
        #expect(!o.dimsLastFrame)  // no card yet
    }

    // MARK: Keyboard-released pill

    @Test func pillOnlyWhileStreamingAndReleased() {
        var o = ViewerSessionOverlay()
        o.keyboardReleased = true
        #expect(!o.showsKeyboardPill)  // not streaming
        o.streamStarted()
        #expect(o.showsKeyboardPill)
        o.keyboardReleased = false
        #expect(!o.showsKeyboardPill)
        o.keyboardReleased = true
        o.streamEnded(frameOnScreen: true)
        o.retrying(title: "r", detail: "", until: 3, now: 0)
        #expect(!o.showsKeyboardPill)  // the card replaces it
        o.streamStarted()
        #expect(o.showsKeyboardPill)  // still released after reconnecting
        o.stopped(title: "s", detail: "")
        #expect(!o.showsKeyboardPill)
    }

    @Test func pillText() {
        #expect(ViewerSessionOverlay.keyboardPillText == "Keyboard released — Click to resume")
    }

    // MARK: Titles

    @Test func titles() {
        #expect(SessionCardText.connecting("Studio") == "Connecting to Studio…")
        #expect(SessionCardText.retrying("Studio", wasStreaming: true) == "Reconnecting to Studio")
        #expect(SessionCardText.retrying("Studio", wasStreaming: false) == "Can't connect to Studio")
        #expect(SessionCardText.stopped("Studio", wasStreaming: true) == "Disconnected from Studio")
        #expect(SessionCardText.stopped("Studio", wasStreaming: false) == "Couldn't connect to Studio")
    }
}

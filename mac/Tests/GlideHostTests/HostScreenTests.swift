import GlideCore
import Testing

// MARK: The host shows a screen the stream can't (PROTOCOL.md §3.7)

@Suite struct HostScreenTests {
    private func streaming() -> ViewerSessionOverlay {
        var o = ViewerSessionOverlay()
        o.streamStarted()
        return o
    }

    @Test func messageShowsAndOnlyHostStateClearsIt() {
        var o = streaming()
        o.hostScreenChanged(HostScreenState(screen: .adminPrompt, access: []))
        #expect(o.card.title == "The PC is asking for an administrator's approval")
        #expect(!o.card.detail.isEmpty)
        #expect(!o.card.showsSpinner)
        #expect(o.card.actions.isEmpty)  // Return and Escape must not end the session
        #expect(o.streaming)
        #expect(o.dimsStoppedPicture)
        // Nothing else a stream does touches it (a late frame only reaches the video view).
        let ticked = o.tick(now: 1_000)
        #expect(!ticked)
        #expect(o.card.isVisible)
        o.hostScreenChanged(HostScreenState(screen: .lock, access: []))
        #expect(o.card.title == HostScreenText.title(.lock))
        o.hostScreenChanged(.desktop)
        #expect(o.card == .hidden)
        #expect(!o.dimsStoppedPicture)
    }

    @Test func aNewStreamStartsAtTheDesktop() {
        var o = streaming()
        o.hostScreenChanged(HostScreenState(screen: .lock, access: []))
        o.streamEnded(frameOnScreen: true)
        o.busy(title: "Connecting to PC…")
        o.hostScreenChanged(HostScreenState(screen: .adminPrompt, access: []))  // late, from the old stream
        #expect(o.card.title == "Connecting to PC…")
        o.streamStarted()
        #expect(o.card == .hidden)
    }

    @Test func everyScreenHasItsWords() {
        for s in HostScreen.allCases where s != .desktop {
            #expect(!HostScreenText.title(s).isEmpty)
            #expect(!HostScreenText.detail(s).isEmpty)
            // Only a Windows computer is called a PC.
            for t in [HostType.linux, .unknown] {
                let words = HostScreenText.title(s, on: t) + HostScreenText.detail(s, on: t) + HostScreenText.viewOnly(s, on: t)
                #expect(words.contains("computer") && !words.contains("PC"))
            }
        }
    }

    @Test func statesAHostMustNotSend() {
        // Input to a screen that isn't shown.
        #expect(HostScreenState(screen: .adminPrompt, access: [.input]).effective.access == [])
        // A normal desktop never locks input out.
        #expect(HostScreenState(screen: .desktop, access: []).effective == .desktop)
        var o = streaming()
        o.hostScreenChanged(HostScreenState(screen: .desktop, access: []))
        #expect(o.card == .hidden)
        // Another session is never seen or controlled.
        #expect(HostScreenState(screen: .otherSession, access: [.shown, .input]).effective.access == [])
        // Allowed as they are; unknown bits are ignored.
        #expect(HostScreenState(screen: .lock, access: [.shown]).effective.access == [.shown])
        #expect(HostScreenState(screen: .lock, access: HostScreenAccess(rawValue: 0xFF)).effective.access == [.shown, .input])
    }

    @Test func theViewerHearsAtTheStartAndOfEveryChange() {
        let lock = HostScreenState(screen: .lock, access: [.shown, .input])
        var t = HostScreenTold()
        let says = [nil, .desktop, .desktop, nil, nil, lock, lock, nil, .desktop].map { t.next($0) }
        #expect(says == [nil, .desktop, nil, .unsure, nil, lock, nil, .unsure, .desktop])
        // A viewer goes on as at the desktop.
        #expect(HostScreenState.unsure.effective == .desktop)
    }

    @Test func closedGateSendsNothingAndReleasesOnce() {
        var g = HostInputGate()
        let ctrl = g.key(0xE0, down: true)
        #expect(ctrl)
        var release = g.setOpen(false)
        #expect(release)
        release = g.setOpen(false)
        #expect(!release)
        for sent in [g.key(0x04, down: true), g.key(0x04, down: false), g.button(0, down: true), g.button(0, down: false)] { #expect(!sent) }
        release = g.setOpen(true)
        #expect(!release)
        let typed = [g.key(0x04, down: true), g.key(0x04, down: false)]
        #expect(typed == [true, true])
    }

    @Test func heldKeysAreNotReplayed() {
        var g = HostInputGate()
        _ = g.key(0xE0, down: true)  // before the prompt
        _ = g.setOpen(false)
        _ = g.key(0x28, down: true)  // Return, pressed at the stopped picture and still down
        _ = g.setOpen(true)
        // Auto-repeat, then the releases.
        let old = [g.key(0x28, down: true), g.key(0x28, down: false), g.key(0xE0, down: false)]
        #expect(old == [false, false, false])
        let new = [g.key(0x28, down: true), g.key(0x28, down: false), g.key(0xE0, down: true)]
        #expect(new == [true, true, true])
    }

    @Test func heldButtonsAreNotReplayed() {
        var g = HostInputGate()
        _ = g.button(0, down: true)  // a drag
        _ = g.setOpen(false)
        _ = g.setOpen(true)
        let release = g.button(0, down: false)
        #expect(!release)
        let click = [g.button(0, down: true), g.button(0, down: false)]
        #expect(click == [true, true])
        // Its release went unseen while the message was up: the next press is a new one.
        _ = g.button(1, down: true)
        _ = g.setOpen(false)
        _ = g.setOpen(true)
        let next = [g.button(1, down: true), g.button(1, down: false)]
        #expect(next == [true, true])
    }

    @Test func releasesSeenElsewhereDontJamKeys() {
        var g = HostInputGate()
        _ = g.key(0x04, down: true)
        _ = g.setOpen(false)
        g.forgetHeld()  // another window took the keyboard
        _ = g.setOpen(true)
        let pressed = g.key(0x04, down: true)
        #expect(pressed)
    }
}

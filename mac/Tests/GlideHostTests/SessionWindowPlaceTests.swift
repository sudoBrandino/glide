import AppKit
import GlideCore
import Testing
@testable import glide_host

/// Where the windows of Show All Displays go.
@Suite @MainActor struct SessionWindowPlaceTests {
    private let vis = NSRect(x: 0, y: 60, width: 1512, height: 871)

    @Test func noWindowLiesExactlyOnAnother() {
        var all: [NSRect] = []
        for _ in 0..<12 {
            let f = SessionWindow.cascade(NSRect(x: 156, y: 130, width: 1200, height: 700), over: all, in: vis)
            #expect(f.size == NSSize(width: 1200, height: 700) && vis.contains(f))
            #expect(!all.contains { abs($0.minX - f.minX) < 32 && abs($0.maxY - f.maxY) < 32 })
            all.append(f)
        }
    }

    /// A small picture made the window smaller than the card over it.
    @Test func theCardFitsInTheSmallestWindow() {
        let card = SessionCardView()
        card.translatesAutoresizingMaskIntoConstraints = false
        card.widthAnchor.constraint(equalToConstant: 420).isActive = true
        card.render(.retrying(title: "Reconnecting to Gaming PC", detail: "Connection to Gaming PC lost (the other computer closed the connection without saying why)", secondsRemaining: 30))
        card.layoutSubtreeIfNeeded()
        let least = SessionWindowSizing.smallest
        #expect(card.fittingSize.height > 100 && card.fittingSize.height + 40 <= least.height && 420 + 40 <= least.width, "\(card.fittingSize)")
    }

    /// Finder's own message can lie over it.
    @Test func aHeldMessageWaitsForSomebody() {
        let t = ToastView()
        t.show("Paste stopped", seconds: 7, hold: true)
        #expect(t.held == 7 && !t.isHidden)
        t.release()
        #expect(t.held == nil && !t.isHidden, "it has its time now")
        t.show("Paste stopped", seconds: 7, hold: true)
        t.show("Sent", seconds: 4)
        #expect(t.held == nil && t.text == "Sent", "the next one goes as usual")
        t.show("Paste stopped", seconds: 7, hold: true)
        t.hide("Paste stopped")
        #expect(t.held == nil)
    }

    @Test func aFreePlaceStays() {
        let f = NSRect(x: 156, y: 130, width: 1200, height: 700)
        #expect(SessionWindow.cascade(f, over: [], in: vis) == f)
        #expect(SessionWindow.cascade(f, over: [NSRect(x: 0, y: 60, width: 1512, height: 871)], in: vis) == f)
        // As large as the screen: there is no other place, and it stays on the screen.
        #expect(vis.contains(SessionWindow.cascade(vis, over: [vis], in: vis)))
    }
}

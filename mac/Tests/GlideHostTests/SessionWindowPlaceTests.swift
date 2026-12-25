import AppKit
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

    @Test func aFreePlaceStays() {
        let f = NSRect(x: 156, y: 130, width: 1200, height: 700)
        #expect(SessionWindow.cascade(f, over: [], in: vis) == f)
        #expect(SessionWindow.cascade(f, over: [NSRect(x: 0, y: 60, width: 1512, height: 871)], in: vis) == f)
        // As large as the screen: there is no other place, and it stays on the screen.
        #expect(vis.contains(SessionWindow.cascade(vis, over: [vis], in: vis)))
    }
}

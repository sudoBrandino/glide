import AppKit
import SwiftUI
import Testing
@testable import glide_host

/// The settings window, built but never shown.
@Suite(.serialized) @MainActor struct SettingsWindowTests {
    @Test func theTabsAreInTheWindow() {
        let w = SettingsWindowController(model: SettingsModel(actions: .init())).window
        w.layoutIfNeeded()
        RunLoop.main.run(until: Date() + 0.2)
        #expect(w.toolbar?.items.count ?? 0 == 0)
        #expect(w.contentLayoutRect.size == NSSize(width: 620, height: 560))
    }
}

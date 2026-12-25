import AppKit
import GlideCore
import SwiftUI
import Testing
@testable import glide_host

/// The main window, built but never shown.
@Suite(.serialized) @MainActor struct ComputerWindowTests {
    private static let frame = "NSWindow Frame GlideViewerConnections"
    /// Most of the time there is no news about updates over the list.
    private static let news = [nil, news(lines: 1)]

    private static func news(lines: Int) -> UpdateShown {
        UpdateShown(title: "Glide 1.0.1 is here", text: String(repeating: "What is new in this version, in some words. ", count: lines * 2 - 1),
                    buttons: [.init(.install, "Update")], close: .later)
    }

    /// The window as it comes up with `saved` as its last frame.
    private func window<T>(_ news: UpdateShown? = nil, saved: String? = nil, _ computers: [SavedConnection] = [], _ check: (NSWindow) throws -> T) rethrows -> T {
        let d = UserDefaults.standard, before = d.object(forKey: Self.frame)
        d.set(saved, forKey: Self.frame)
        let list = ConnectionListController(updates: UpdatesModel(card: UpdateCard(state: UpdateShown(title: "Glide")), banner: news),
                                            load: { ViewerConfig(connections: computers) })
        list.window.layoutIfNeeded()
        defer {
            list.window.setFrameAutosaveName("")
            d.set(before, forKey: Self.frame)
        }
        return try check(list.window)
    }

    private func views<V: NSView>(_ type: V.Type, in v: NSView?) -> [V] { (v?.subviews ?? []).flatMap { [$0 as? V].compactMap { $0 } + views(type, in: $0) } }

    private func resize(_ w: NSWindow, _ width: CGFloat, _ height: CGFloat) {
        w.setFrame(NSRect(x: 0, y: 0, width: width, height: height), display: false)
        w.layoutIfNeeded()
    }

    @Test(arguments: news) func aNewWindowHasItsSize(_ news: UpdateShown?) {
        window(news) { #expect($0.contentLayoutRect.size == NSSize(width: 660, height: 480)) }
    }

    @Test(arguments: news) func itTakesEverySizeFromTheSmallestOn(_ news: UpdateShown?) {
        window(news) { w in
            for size in [w.minSize, NSSize(width: 1400, height: 800), NSSize(width: 700, height: 340)] {
                resize(w, size.width, size.height)
                #expect(w.frame.size == size)
            }
        }
    }

    @Test(arguments: news) func aSavedSizeComesBack(_ news: UpdateShown?) {
        window(news, saved: "100 100 800 600 0 0 1512 944 ") { #expect($0.frame.size == NSSize(width: 800, height: 600)) }
        // Too small: as small as it may be.
        window(news, saved: "100 100 210 300 0 0 1512 944 ") { #expect($0.frame.size == $0.minSize) }
    }
}

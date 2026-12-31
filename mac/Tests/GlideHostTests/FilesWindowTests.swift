import AppKit
import CryptoKit
import GlideCore
import Testing
@testable import glide_host

/// The window with another computer's files, built but never shown or connected.
@Suite(.serialized) @MainActor struct FilesWindowTests {
    @Test func aLongSelectionSummaryKeepsTheWindowsSize() throws {
        let link = FilesLink(target: ViewerTarget(host: "127.0.0.1", port: 7421), label: "PC", identity: .init(), candidates: nil)
        let files = FilesWindow(link: link, label: "PC"), w = files.window
        defer { w.setFrameAutosaveName("") }
        func searchField(in view: NSView) -> NSSearchField? {
            if let field = view as? NSSearchField { return field }
            for child in view.subviews {
                if let field = searchField(in: child) { return field }
            }
            return nil
        }
        let content = try #require(w.contentView)
        let search = try #require(searchField(in: content))
        let row = try #require(search.superview as? NSStackView)
        let summary = try #require(row.arrangedSubviews.last as? NSTextField)
        summary.stringValue = "100000 selected · 1000 skipped · Includes folder contents · Size unknown · 100000 of 100000 shown"
        summary.isHidden = false
        w.setFrame(NSRect(origin: .zero, size: w.minSize), display: false)
        w.layoutIfNeeded()
        #expect(w.frame.size == w.minSize)
        #expect(search.frame.width >= 100)
        #expect(summary.frame.width > 0 && summary.frame.width < summary.intrinsicContentSize.width, "it truncates")
    }
}

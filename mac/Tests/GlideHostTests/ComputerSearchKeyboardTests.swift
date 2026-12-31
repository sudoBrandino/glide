import AppKit
import GlideCore
import Testing
@testable import glide_host

/// Send keyboard commands directly to the unshown picker. No system events or network connections.
@Suite(.serialized) @MainActor struct ComputerSearchKeyboardTests {
    private func find<V: NSView>(_ type: V.Type, in view: NSView?) -> V? {
        if let match = view as? V { return match }
        for child in view?.subviews ?? [] {
            if let match = find(type, in: child) { return match }
        }
        return nil
    }

    @Test func returnWaitsForAChoiceWhenSeveralComputersMatch() throws {
        let desk = SavedConnection(name: "Desk", address: "desk.local", group: "Home")
        let laptop = SavedConnection(name: "Laptop", address: "laptop.local", group: "Home")
        var config = ViewerConfig(connections: [desk])
        let list = ConnectionListController(load: { config })
        defer { list.window.setFrameAutosaveName("") }
        let search = try #require(find(NSSearchField.self, in: list.window.contentView))
        let table = try #require(find(NSTableView.self, in: list.window.contentView))
        var connected: [String] = []
        list.onConnect = { connected.append($0.id) }
        func pressReturn() {
            #expect(list.control(search, textView: NSTextView(), doCommandBy: #selector(NSResponder.insertNewline(_:))))
        }

        search.stringValue = "home local"
        list.reload()
        try #require(table.selectedRow == 1) // Skip the group header.
        pressReturn()
        #expect(connected == [desk.id])

        config.connections.append(laptop) // A refresh makes the same query ambiguous.
        list.reload()
        #expect(table.selectedRow == -1)
        pressReturn()
        #expect(connected == [desk.id])

        #expect(list.control(search, textView: NSTextView(), doCommandBy: #selector(NSResponder.moveDown(_:))))
        #expect(table.selectedRow == 1)
        table.selectRowIndexes(IndexSet(integer: 2), byExtendingSelection: false)
        list.reload()
        #expect(table.selectedRow == 2)
        pressReturn()
        #expect(connected == [desk.id, laptop.id])

        search.stringValue = "local home"
        list.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: search))
        #expect(table.selectedRow == -1)
        pressReturn()
        #expect(connected == [desk.id, laptop.id])
    }

    @Test(arguments: [true, false]) func escapeClearsSearchAndKeepsTheSelectedFavorite(afterDown: Bool) throws {
        let config = ViewerConfig(connections: [
            SavedConnection(name: "Desk", address: "desk.local", group: "Home", favorite: true),
            SavedConnection(name: "Studio", address: "studio.local", group: "Home", favorite: true),
            SavedConnection(name: "TV", address: "tv.local", group: "Home"),
        ])
        let list = ConnectionListController(load: { config })
        let window = list.window
        defer { window.setFrameAutosaveName("") }
        list.onConnect = { _ in Issue.record("Escape started a connection") }
        let search = try #require(find(NSSearchField.self, in: window.contentView))
        let favorites = try #require(search.nextKeyView as? NSButton)
        let table = try #require(find(NSTableView.self, in: window.contentView))
        favorites.performClick(nil)
        search.stringValue = "Studio"
        list.reload()
        try #require(table.numberOfRows == 2 && table.selectedRow == 1)
        try #require(window.makeFirstResponder(search))
        if afterDown {
            try #require(list.control(search, textView: NSTextView(), doCommandBy: #selector(NSResponder.moveDown(_:))))
            #expect(window.firstResponder === table)
        }
        let escape = try #require(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                                windowNumber: window.windowNumber, context: nil, characters: "\u{1b}",
                                                charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53))
        window.sendEvent(escape)
        #expect(search.stringValue.isEmpty)
        #expect(window.firstResponder === table)
        #expect(favorites.state == .on)
        #expect(table.numberOfRows == 3 && table.selectedRow == 2) // Home, Desk, Studio
    }
}

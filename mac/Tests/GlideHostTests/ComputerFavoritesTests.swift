import AppKit
import GlideCore
import Testing
@testable import glide_host

@Suite struct ComputerFavoritesTests {
    @Test func searchKeepsGroupOrderAndSkipsNonfavorites() {
        let config = ViewerConfig(connections: [
            SavedConnection(name: "Desk", address: "desk.local", group: "Work", favorite: true),
            SavedConnection(name: "Box", address: "box.local", group: "Home"),
            SavedConnection(name: "Study", address: "study.local", group: "Home", favorite: true),
            SavedConnection(name: "TV", address: "tv.local", favorite: true),
        ])
        func names(_ query: String, favoritesOnly: Bool = true) -> [String] {
            PickerContents(config: config, status: nil, filter: query).savedRows(favoritesOnly: favoritesOnly).map(\.name)
        }
        #expect(names("") == ["TV", "Study", "Desk"])
        #expect(names(" HOME ") == ["Study"])
        #expect(names("box.local").isEmpty)
        #expect(names("box.local", favoritesOnly: false) == ["Box"])
    }

    @Test func peerSearchKeepsSavedIdentityAndSeparateDiscovery() {
        let desk = SavedConnection(name: "Desk", address: "desk.example.ts.net", favorite: true)
        let other = SavedConnection(name: "Other", address: desk.address)
        let peer = TailscaleNode(id: "desk", hostName: "Desk", dnsName: desk.address, os: .windows, tailscaleIPs: ["100.64.0.22"], online: true)
        let box = TailscaleNode(id: "box", hostName: "Box", dnsName: nil, os: .windows, tailscaleIPs: ["100.64.0.23"], online: true)
        let me = TailscaleNode(id: "me", hostName: "Mac", dnsName: nil, os: .macOS, tailscaleIPs: ["100.64.0.20"], online: true)
        let status = TailscaleStatus(backendState: .running, magicDNSEnabled: true, selfNode: me, peers: [peer, box])
        let contents = PickerContents(config: ViewerConfig(connections: [other, desk]), status: status, filter: "100.64.0.")
        #expect(contents.savedRows(favoritesOnly: true).map(\.id) == [desk.id])
        #expect(contents.presence[desk.id] == true)
        #expect(contents.discovered == [box])
        let hidden = PickerContents(config: ViewerConfig(connections: [other]), status: status, filter: "100.64.0.22")
        #expect(hidden.savedRows(favoritesOnly: true).isEmpty)
        #expect(hidden.discovered.isEmpty)
    }

    @MainActor @Test func addAndConnectRevealsOnlyTheSavedID() throws {
        let desk = SavedConnection(name: "Desk", address: "desk.local", favorite: true)
        let box = SavedConnection(name: "Box", address: "box.local")
        var config = ViewerConfig(connections: [desk, box])
        let list = ConnectionListController(load: { config })
        defer { list.window.setFrameAutosaveName("") }
        var connected: [String] = []
        list.onConnect = { connected.append($0.id) }
        func searchField(in view: NSView) -> NSSearchField? {
            if let field = view as? NSSearchField { return field }
            for child in view.subviews {
                if let field = searchField(in: child) { return field }
            }
            return nil
        }
        let content = try #require(list.window.contentView)
        let search = try #require(searchField(in: content))
        let toggle = try #require(search.nextKeyView as? NSButton)
        toggle.performClick(nil)
        search.stringValue = "unrelated"
        list.reload(select: desk.id, revealAdded: true)
        #expect(search.stringValue.isEmpty && toggle.state == .on)
        list.connectAdded(desk.id)
        #expect(connected == [desk.id])

        list.reload(select: box.id) // Add Only leaves the filter alone.
        #expect(toggle.state == .on && connected == [desk.id])
        list.reload(select: box.id, revealAdded: true)
        #expect(toggle.state == .off)
        list.connectAdded(box.id)
        #expect(connected == [desk.id, box.id])

        // The row disappears before the editor closes. Never dial the fallback.
        config.connections = [desk]
        list.reload(select: box.id, revealAdded: true)
        list.connectAdded(box.id)
        #expect(connected == [desk.id, box.id])
    }

    /// Exercise the controls without showing a window or opening a connection.
    @MainActor @Test func togglingPreservesSearchAndNeverConnects() throws {
        let config = ViewerConfig(connections: [
            SavedConnection(name: "Desk", address: "desk.local", group: "Work", favorite: true),
            SavedConnection(name: "Box", address: "box.local", group: "Home"),
        ])
        let updates = UpdatesModel(card: UpdateCard(state: UpdateShown(title: "Glide")), banner: nil)
        let list = ConnectionListController(updates: updates, load: { config })
        let window = list.window
        defer { window.setFrameAutosaveName("") }
        var connected = false
        list.onConnect = { _ in connected = true }
        func views<V: NSView>(_ type: V.Type, in view: NSView?) -> [V] {
            (view?.subviews ?? []).flatMap { [$0 as? V].compactMap { $0 } + views(type, in: $0) }
        }
        let search = try #require(views(NSSearchField.self, in: window.contentView).first)
        let toggle = try #require(search.nextKeyView as? NSButton)
        let table = try #require(views(NSTableView.self, in: window.contentView).first)
        try #require(toggle.title == "Favorites only")
        #expect(toggle.state == .off)
        #expect(toggle.keyEquivalent.lowercased() == "f")
        #expect(toggle.keyEquivalentModifierMask == [.command, .shift])
        #expect(table.numberOfRows == 4)
        toggle.performClick(nil)
        try #require(table.numberOfRows == 2)
        #expect(views(NSTextField.self, in: window.contentView).contains { $0.stringValue == "1 saved favorite" })
        #expect(list.tableView(table, isGroupRow: 0))
        table.deselectAll(nil)
        #expect(list.control(search, textView: NSTextView(), doCommandBy: #selector(NSResponder.moveDown(_:))))
        #expect(table.selectedRow == 1)
        search.stringValue = "Home"
        list.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: search))
        #expect(table.numberOfRows == 0)
        #expect(table.selectedRow == -1)
        #expect(views(NSTextField.self, in: window.contentView).contains { $0.stringValue == "No matching favorites" })
        toggle.performClick(nil)
        #expect(search.stringValue == "Home")
        #expect(table.numberOfRows == 2)
        #expect(table.selectedRow == 1)
        #expect(!connected)
    }
}

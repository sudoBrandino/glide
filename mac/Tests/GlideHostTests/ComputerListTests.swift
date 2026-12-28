import AppKit
import GlideCore
import Testing
@testable import glide_host

// MARK: The computer list's rows (ConnectionList.swift)

/// What a saved computer's row says: pure, no window or table.
@Suite struct ComputerListTests {
    private func rows(_ connections: [SavedConnection], now: Date = Date()) -> [ConnectionRow] {
        ViewerConfig(connections: connections).connectionRows(now: now)
    }

    @Test func unpairedWindowsPC() throws {
        let pc = SavedConnection(name: "Gaming PC", address: "192.168.1.20", system: .windows)
        let r = try #require(rows([pc]).first)
        let look = ComputerRowLook.saved(r, kind: pc.kind, lanBlocked: nil)
        #expect(look.symbol == "display")
        #expect(look.kind == "Windows PC")
        #expect(look.title == "Gaming PC")
        #expect(look.subtitle == r.address)
        #expect(look.badge == "Not paired yet")
        #expect(look.badgeTone == .muted)
        #expect(look.detail == "Never connected")
        #expect(!look.dimmed)
    }

    /// Every computer that was typed in was called a PC. The icon is a plain display for each.
    @Test func eachKindHasItsName() {
        let looks = HostType.allCases.map { ComputerRowLook.icon($0) }
        #expect(looks.map(\.kind) == ["Computer", "Mac", "Windows PC", "Linux computer"])
        #expect(Set(looks.map(\.symbol)) == ["display"])
        #expect(NSImage(systemSymbolName: "display", accessibilityDescription: nil) != nil)
    }

    /// A file edited by hand can have an entry without a name. Its session's window had one, its row didn't.
    @Test func anEntryWithoutANameIsCalledAsItsComputer() throws {
        let c = SavedConnection(name: " ", address: "desk.local"), t = try #require(c.target)
        var config = ViewerConfig(connections: [c, SavedConnection(name: "Box", address: "box.local")])
        #expect(config.shownName(of: c) == "desk.local")
        #expect(config.connectionRows().map(\.name) == ["Box", "desk.local"])
        config.pin(t, key: Data(repeating: 7, count: 32), name: "Desk", at: Date())
        #expect(config.shownName(of: c) == "Desk")
        #expect(config.connectionRows(filter: "desk").map(\.name) == ["Desk"])
        #expect(config.shownName(of: config.connections[1]) == "Box")
    }

    @Test func macFavoriteRecentlyUsed() throws {
        let now = Date()
        let used = ISO8601DateFormatter().string(from: now.addingTimeInterval(-3 * 3600))
        let r = try #require(rows([SavedConnection(name: "Studio", platform: "mac", address: "studio.local", favorite: true,
                                                   lastConnected: used)], now: now).first)
        let look = ComputerRowLook.saved(r, kind: .mac, lanBlocked: nil)
        #expect(look.symbol == "display")
        #expect(look.favorite)
        #expect(look.detail == "Last used 3 hours ago")
    }

    @Test func unsupportedIsDimmedAndRed() throws {
        let r = try #require(rows([SavedConnection(name: "Box", platform: "linux", address: "box.local")]).first)
        let look = ComputerRowLook.saved(r, kind: .linux, lanBlocked: nil)
        #expect(look.badgeTone == .bad)
        #expect(look.dimmed)
    }

    @Test func lanBlockedWins() throws {
        let r = try #require(rows([SavedConnection(name: "Gaming PC", address: "192.168.1.20")]).first)
        let look = ComputerRowLook.saved(r, kind: .windows, lanBlocked: "turned off by your organization")
        #expect(look.badge == "LAN turned off by your organization")
        #expect(look.badgeTone == .bad)
        #expect(look.dimmed)
    }

    @Test(arguments: [("Never", "Never connected"), ("Unknown", "Last use unknown"), ("Just now", "Last used just now"),
                      ("Yesterday", "Last used yesterday"), ("5 minutes ago", "Last used 5 minutes ago"),
                      ("2026-01-02", "Last used 2026-01-02")])
    func lastUsed(_ raw: String, _ expected: String) {
        #expect(ComputerRowLook.lastUsedText(raw) == expected)
    }
}

@Suite struct PickerContentsTests {
    @Test func matchesByPinKeyAndKeepsSavedIdentity() throws {
        let pc = SavedConnection(name: "Gaming PC", address: "DESK.example.ts.net:7421", favorite: true)
        let other = SavedConnection(name: "Other port", address: "desk.example.ts.net:8001")
        var config = ViewerConfig(connections: [pc, other])
        let target = try #require(pc.target)
        config.pin(target, key: Data(repeating: 7, count: 32), name: "Desk", at: Date())
        let peer = TailscaleNode(id: "pc", hostName: "Desk", dnsName: "desk.example.ts.net", os: .windows,
                                 tailscaleIPs: ["100.64.0.22"], online: true)
        let me = TailscaleNode(id: "me", hostName: "Mac", dnsName: nil, os: .macOS, tailscaleIPs: ["100.64.0.20"], online: true)
        let status = TailscaleStatus(backendState: .running, magicDNSEnabled: true, selfNode: me, peers: [peer])
        let all = PickerContents(config: config, status: status, filter: "")
        #expect(all.saved.map(\.id) == [pc.id, other.id])
        #expect(all.discovered.isEmpty)
        #expect(all.presence == [pc.id: true])
        let byIP = PickerContents(config: config, status: status, filter: "100.64.0.22")
        let row = try #require(byIP.saved.first)
        #expect(row.id == pc.id && row.favorite && row.paired)
        #expect(ComputerRowLook.saved(row, kind: pc.kind, lanBlocked: nil).badge == "Paired with Desk")
        #expect(byIP.discovered.isEmpty)
        let separate = PickerContents(config: ViewerConfig(connections: [other]), status: status, filter: "")
        #expect(separate.discovered == [peer])
        #expect(PickerContents(config: config, status: nil, filter: "100.64.0.22").saved.isEmpty)
    }
}

/// "Add Computer" with the computers that wait to be paired.
@Suite @MainActor struct AddNearbyTests {
    @Test func aClickFillsInTheForm() throws {
        let e = ConnectionEditor(title: "Add Computer", saveTitle: "Add", draft: ConnectionDraft(), groups: [], looksNearby: true)
        let v = try #require(e.nearby)
        #expect(v.rows.isEmpty)
        var list = NearbyList()
        list.add(name: "Studio PC", host: "studio-pc.local.", port: 7421)
        list.add(name: "Box", host: "box.local.", port: 7422)
        v.show(list.found.map { ($0, $0.name == "Box" ? "My box" : nil) }, isBlocked: false)
        #expect(v.rows.map(\.isEnabled) == [true, false], "one that is saved can't be added again")
        v.rows[0].performClick(nil)
        #expect(e.draft == ConnectionDraft(name: "Studio PC", address: "studio-pc.local", port: "7421"))
        v.show([], isBlocked: true)
        #expect(v.rows.isEmpty)
    }

    @Test func editingDoesNotLook() {
        #expect(ConnectionEditor(title: "Edit", saveTitle: "Save", draft: ConnectionDraft(address: "a"), groups: []).nearby == nil)
    }
}
